use std::collections::{BTreeMap, HashMap};

use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
};

use crate::config::NvmlPolicy;
use crate::metrics::nvml::{NvmlBackend, NvmlBridge};
use crate::metrics::pdh::{
    parse_gpu_adapter_luid, parse_gpu_engine_instance, CounterHandle, PdhQuery, WildcardItem,
};
use crate::metrics::{GpuAdapterMetrics, GpuEngineDetail, GpuMetrics, NvmlStatus};

const PATH_GPU_ENGINE_UTIL: &str = r"\GPU Engine(*)\Utilization Percentage";
const PATH_GPU_DEDICATED_MEM: &str = r"\GPU Adapter Memory(*)\Dedicated Usage";
const PCI_VENDOR_NVIDIA: u32 = 0x10DE;

/// Cached static DXGI adapter metadata keyed by 64-bit `AdapterLuid`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DxgiAdapterInfo {
    pub luid: u64,
    pub name: String,
    pub vram_total_bytes: u64,
    pub vendor_id: u32,
    pub is_software: bool,
}

/// Dual-GPU-safe collector backed by shared PDH wildcard counters, a one-time DXGI LUID lookup
/// cache, and an anti-wake [`NvmlBridge`].
pub struct GpuCollector {
    engine_counter: Option<CounterHandle>,
    mem_counter: Option<CounterHandle>,
    dxgi_cache: HashMap<u64, DxgiAdapterInfo>,
    nvml: NvmlBridge,
}

impl GpuCollector {
    /// Registers GPU wildcard counters on the shared [`PdhQuery`] (gracefully degrading when
    /// counters are absent) and caches static DXGI adapter metadata once at startup.
    ///
    /// Registered counters:
    /// - `\GPU Engine(*)\Utilization Percentage`
    /// - `\GPU Adapter Memory(*)\Dedicated Usage`
    pub fn new(pdh: &mut PdhQuery) -> Self {
        let engine_counter = match pdh.add_english_counter(PATH_GPU_ENGINE_UTIL) {
            Ok(h) => Some(h),
            Err(err) => {
                log::info!("PDH counter '{PATH_GPU_ENGINE_UTIL}' unavailable: {err}");
                None
            }
        };

        let mem_counter = match pdh.add_english_counter(PATH_GPU_DEDICATED_MEM) {
            Ok(h) => Some(h),
            Err(err) => {
                log::info!("PDH counter '{PATH_GPU_DEDICATED_MEM}' unavailable: {err}");
                None
            }
        };

        let dxgi_cache = query_dxgi_adapters();

        Self {
            engine_counter,
            mem_counter,
            dxgi_cache,
            nvml: NvmlBridge::new(),
        }
    }

    /// Creates a collector with a custom [`NvmlBackend`] and pre-seeded DXGI cache (for tests).
    pub fn with_parts(
        engine_counter: Option<CounterHandle>,
        mem_counter: Option<CounterHandle>,
        dxgi_cache: HashMap<u64, DxgiAdapterInfo>,
        nvml_backend: Box<dyn NvmlBackend>,
    ) -> Self {
        Self {
            engine_counter,
            mem_counter,
            dxgi_cache,
            nvml: NvmlBridge::with_backend(nvml_backend),
        }
    }

    /// Samples GPU metrics from the already-collected `pdh` query.
    ///
    /// Assumes the caller has already called `pdh.collect()`. Only polls NVML when `slow_tick` is
    /// `true` and permitted by `nvml_policy`. Returns `None` when GPU counters are unavailable so
    /// the UI hides the GPU block instead of displaying a fake `0%`.
    pub fn sample(
        &mut self,
        pdh: &PdhQuery,
        nvml_policy: NvmlPolicy,
        slow_tick: bool,
    ) -> Option<GpuMetrics> {
        let eng_handle = self.engine_counter?;

        let engine_items = match pdh.get_wildcard_array(eng_handle) {
            Ok(items) => items,
            Err(err) => {
                log::debug!("failed to read GPU engine wildcard array: {err}");
                return None;
            }
        };

        if engine_items.is_empty() {
            return None;
        }

        let mem_items = match self.mem_counter {
            Some(mem_handle) => match pdh.get_wildcard_array(mem_handle) {
                Ok(items) => items,
                Err(err) => {
                    log::debug!("failed to read GPU memory wildcard array: {err}");
                    Vec::new()
                }
            },
            None => Vec::new(),
        };

        build_gpu_metrics(
            &engine_items,
            &mem_items,
            &self.dxgi_cache,
            &mut self.nvml,
            nvml_policy,
            slow_tick,
        )
    }
}

/// Pure two-level aggregation over `\GPU Engine(*)\Utilization Percentage` wildcard items.
///
/// 1. **Level 1 (same physical engine, sum across PIDs)**:
///    Groups by `(luid, phys, eng, eng_type)`, sums `value` across all PIDs, and clamps each
///    physical engine to `0.0..=100.0`.
/// 2. **Level 2 (per adapter, group by `eng_type` and take `max` across engines)**:
///    - Multiple physical instances of the same `(luid, eng_type)` take `max` into `engines`.
///    - `util_3d_pct` is the value of `eng_type == "3D"` (ASCII case-insensitive), or `0.0`.
///    - `util_max_pct` is the `max` across all engines of that LUID (never summed across engines).
pub fn aggregate_gpu_engines(items: &[WildcardItem]) -> Vec<GpuAdapterMetrics> {
    // Stage 1: sum across PIDs for each physical engine (luid, phys, eng, eng_type), clamped to 100.0.
    let mut per_phys_engine: BTreeMap<(u64, u32, u32, String), f64> = BTreeMap::new();

    for item in items {
        if !item.value.is_finite() {
            continue;
        }
        let Some(key) = parse_gpu_engine_instance(&item.instance_name) else {
            continue;
        };
        let sanitized = item.value.max(0.0);
        let entry = per_phys_engine
            .entry((key.luid, key.phys, key.eng, key.eng_type))
            .or_insert(0.0);
        *entry = (*entry + sanitized).clamp(0.0, 100.0);
    }

    // Stage 2: per LUID, take max across physical instances of each eng_type, and max across all engines.
    let mut by_luid: BTreeMap<u64, BTreeMap<String, f64>> = BTreeMap::new();
    for ((luid, _phys, _eng, eng_type), util) in per_phys_engine {
        by_luid
            .entry(luid)
            .or_default()
            .entry(eng_type)
            .and_modify(|cur| *cur = cur.max(util))
            .or_insert(util);
    }

    by_luid
        .into_iter()
        .map(|(luid, eng_map)| {
            let mut util_3d: f64 = 0.0;
            let mut util_max: f64 = 0.0;
            let mut engines = Vec::with_capacity(eng_map.len());

            for (eng_type, util) in eng_map {
                let clamped = util.clamp(0.0, 100.0);
                if eng_type.eq_ignore_ascii_case("3D") {
                    util_3d = util_3d.max(clamped);
                }
                util_max = util_max.max(clamped);
                engines.push(GpuEngineDetail {
                    eng_type,
                    util_pct: clamped as f32,
                });
            }

            GpuAdapterMetrics {
                luid,
                name: String::new(),
                util_3d_pct: util_3d as f32,
                util_max_pct: util_max as f32,
                engines,
                vram_used_bytes: 0,
                vram_total_bytes: 0,
                nvml: NvmlStatus::Unavailable,
            }
        })
        .collect()
}

/// Maps `\GPU Adapter Memory(*)\Dedicated Usage` wildcard items to `luid -> vram_used_bytes`.
///
/// Only dedicated VRAM usage is mapped; `Shared Usage` is never added.
pub fn aggregate_gpu_memory(items: &[WildcardItem]) -> BTreeMap<u64, u64> {
    let mut by_luid: BTreeMap<u64, u64> = BTreeMap::new();
    for item in items {
        if !item.value.is_finite() {
            continue;
        }
        let Some(luid) = parse_gpu_adapter_luid(&item.instance_name) else {
            continue;
        };
        let bytes = if item.value > 0.0 {
            item.value.round() as u64
        } else {
            0
        };
        by_luid
            .entry(luid)
            .and_modify(|cur| *cur = (*cur).max(bytes))
            .or_insert(bytes);
    }
    by_luid
}

/// Selects the active GPU adapter index:
/// highest `util_3d_pct` wins; ties prefer larger dedicated VRAM (`vram_total_bytes`), then
/// higher `util_max_pct` and `vram_used_bytes`.
pub fn select_active_adapter(adapters: &[GpuAdapterMetrics]) -> usize {
    if adapters.is_empty() {
        return 0;
    }

    let mut best_idx = 0usize;
    for (idx, cand) in adapters.iter().enumerate().skip(1) {
        let best = &adapters[best_idx];
        let cand_3d = sanitize_pct(cand.util_3d_pct);
        let best_3d = sanitize_pct(best.util_3d_pct);

        let ord = cand_3d
            .total_cmp(&best_3d)
            .then_with(|| cand.vram_total_bytes.cmp(&best.vram_total_bytes))
            .then_with(|| {
                sanitize_pct(cand.util_max_pct).total_cmp(&sanitize_pct(best.util_max_pct))
            })
            .then_with(|| cand.vram_used_bytes.cmp(&best.vram_used_bytes));

        if ord.is_gt() {
            best_idx = idx;
        }
    }
    best_idx
}

/// Full pure composition pipeline combining engine aggregation, dedicated VRAM, static DXGI
/// adapter info, NVML anti-wake policy, and active adapter selection.
pub fn build_gpu_metrics(
    engine_items: &[WildcardItem],
    mem_items: &[WildcardItem],
    dxgi_cache: &HashMap<u64, DxgiAdapterInfo>,
    nvml: &mut NvmlBridge,
    nvml_policy: NvmlPolicy,
    slow_tick: bool,
) -> Option<GpuMetrics> {
    let engine_adapters = aggregate_gpu_engines(engine_items);
    let mem_by_luid = aggregate_gpu_memory(mem_items);

    if engine_adapters.is_empty() && mem_by_luid.is_empty() {
        return None;
    }

    let mut by_luid: BTreeMap<u64, GpuAdapterMetrics> = BTreeMap::new();
    for adapter in engine_adapters {
        by_luid.insert(adapter.luid, adapter);
    }

    for (luid, vram_used_bytes) in mem_by_luid {
        let entry = by_luid.entry(luid).or_insert_with(|| GpuAdapterMetrics {
            luid,
            ..Default::default()
        });
        entry.vram_used_bytes = vram_used_bytes;
    }

    // Include idle hardware adapters known from DXGI (e.g. a sleeping RTX 4080 with 0 active
    // PDH engine instances) so hover popups can report `SLEEP` without waking the dGPU.
    for (&luid, info) in dxgi_cache {
        if !info.is_software {
            by_luid.entry(luid).or_insert_with(|| GpuAdapterMetrics {
                luid,
                ..Default::default()
            });
        }
    }

    let has_hardware = by_luid
        .keys()
        .any(|luid| !dxgi_cache.get(luid).is_some_and(|info| info.is_software));

    let mut adapters: Vec<GpuAdapterMetrics> = Vec::with_capacity(by_luid.len());
    for (luid, mut adapter) in by_luid {
        let dxgi_info = dxgi_cache.get(&luid);
        if has_hardware && dxgi_info.is_some_and(|info| info.is_software) {
            continue;
        }

        if let Some(info) = dxgi_info {
            adapter.name = info.name.clone();
            adapter.vram_total_bytes = info.vram_total_bytes;
        } else if adapter.name.is_empty() {
            adapter.name = format!("GPU 0x{luid:016X}");
        }

        let vendor_id = dxgi_info.map(|info| info.vendor_id);
        if is_nvidia_adapter(vendor_id, &adapter.name) {
            let reading = nvml.poll(
                luid,
                &adapter.name,
                adapter.util_max_pct,
                nvml_policy,
                slow_tick,
            );
            adapter.nvml = reading.status;
            if adapter.vram_total_bytes == 0 {
                if let Some(mem) = reading.memory {
                    adapter.vram_total_bytes = mem.total;
                }
            }
        } else {
            adapter.nvml = NvmlStatus::Unavailable;
        }

        adapters.push(adapter);
    }

    if adapters.is_empty() {
        return None;
    }

    let active_index = select_active_adapter(&adapters);
    Some(GpuMetrics {
        active_index,
        adapters,
    })
}

#[inline]
fn sanitize_pct(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

#[inline]
fn is_nvidia_adapter(vendor_id: Option<u32>, name: &str) -> bool {
    match vendor_id {
        Some(vid) => vid == PCI_VENDOR_NVIDIA,
        None => name.to_ascii_lowercase().contains("nvidia"),
    }
}

/// One-time DXGI adapter enumeration at startup (`IDXGIFactory1::EnumAdapters1`).
///
/// Maps each adapter's 64-bit `AdapterLuid` to its display name, dedicated VRAM capacity,
/// PCI vendor ID, and software flag without creating a D3D device.
fn query_dxgi_adapters() -> HashMap<u64, DxgiAdapterInfo> {
    let mut map = HashMap::new();

    // SAFETY: `CreateDXGIFactory1` creates a DXGI factory for adapter metadata enumeration.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        log::info!("CreateDXGIFactory1 failed; GPU names/VRAM capacities will use fallback");
        return map;
    };

    let mut idx: u32 = 0;
    loop {
        // SAFETY: `idx` enumerates adapters until `DXGI_ERROR_NOT_FOUND`.
        let adapter = match unsafe { factory.EnumAdapters1(idx) } {
            Ok(a) => a,
            Err(err) => {
                if err.code() != DXGI_ERROR_NOT_FOUND {
                    log::debug!("EnumAdapters1({idx}) stopped with error: {err}");
                }
                break;
            }
        };
        idx = idx.saturating_add(1);

        // SAFETY: `adapter` is a valid `IDXGIAdapter1` returned by `EnumAdapters1`.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };

        let luid =
            ((desc.AdapterLuid.HighPart as u32 as u64) << 32) | (desc.AdapterLuid.LowPart as u64);
        let nul_pos = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..nul_pos])
            .trim()
            .to_string();
        let is_software = (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0;

        map.insert(
            luid,
            DxgiAdapterInfo {
                luid,
                name,
                vram_total_bytes: desc.DedicatedVideoMemory as u64,
                vendor_id: desc.VendorId,
                is_software,
            },
        );
    }

    map
}
