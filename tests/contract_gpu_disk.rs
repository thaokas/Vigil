use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use vigil::config::NvmlPolicy;
use vigil::metrics::disk::{build_disk_metrics, clamp_disk_busy_pct, DiskCollector};
use vigil::metrics::gpu::{
    aggregate_gpu_engines, aggregate_gpu_memory, build_gpu_metrics, select_active_adapter,
    DxgiAdapterInfo, GpuCollector,
};
use vigil::metrics::nvml::{NvmlBackend, NvmlBridge, NvmlMemory, NvmlReading};
use vigil::metrics::pdh::{PdhQuery, WildcardItem};
use vigil::metrics::{GpuAdapterMetrics, NvmlStatus};

const LUID_RTX_4080: u64 = 0x0000_0000_0001_2A3B;
const LUID_AMD_610M: u64 = 0x0000_0000_0001_5C7D;
const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

fn eng_item(pid: u32, luid: u64, phys: u32, eng: u32, eng_type: &str, value: f64) -> WildcardItem {
    let hi = (luid >> 32) as u32;
    let lo = luid as u32;
    WildcardItem {
        instance_name: format!(
            "pid_{pid}_luid_0x{hi:08X}_0x{lo:08X}_phys_{phys}_eng_{eng}_engtype_{eng_type}"
        ),
        value,
    }
}

fn mem_item(luid: u64, phys: u32, bytes: u64) -> WildcardItem {
    let hi = (luid >> 32) as u32;
    let lo = luid as u32;
    WildcardItem {
        instance_name: format!("luid_0x{hi:08X}_0x{lo:08X}_phys_{phys}"),
        value: bytes as f64,
    }
}

fn dual_gpu_dxgi_cache() -> HashMap<u64, DxgiAdapterInfo> {
    let mut cache = HashMap::new();
    cache.insert(
        LUID_RTX_4080,
        DxgiAdapterInfo {
            luid: LUID_RTX_4080,
            name: "NVIDIA GeForce RTX 4080 Laptop GPU".to_string(),
            vram_total_bytes: 16 * GIB,
            vendor_id: 0x10DE,
            is_software: false,
        },
    );
    cache.insert(
        LUID_AMD_610M,
        DxgiAdapterInfo {
            luid: LUID_AMD_610M,
            name: "AMD Radeon(TM) 610M".to_string(),
            vram_total_bytes: 2 * GIB,
            vendor_id: 0x1002,
            is_software: false,
        },
    );
    cache
}

struct MockNvmlBackend {
    calls: Arc<AtomicUsize>,
    reading: NvmlReading,
}

impl MockNvmlBackend {
    fn new(calls: Arc<AtomicUsize>, temp_c: u32, power_w: f32) -> Self {
        Self {
            calls,
            reading: NvmlReading {
                status: NvmlStatus::Active { temp_c, power_w },
                memory: Some(NvmlMemory {
                    total: 16 * GIB,
                    free: 8 * GIB,
                    used: 8 * GIB,
                }),
            },
        }
    }
}

impl NvmlBackend for MockNvmlBackend {
    fn query(&mut self, _adapter_name: &str) -> NvmlReading {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.reading
    }
}

#[test]
fn same_engine_sums_across_pids() {
    let items = vec![
        eng_item(100, LUID_RTX_4080, 0, 0, "3D", 40.0),
        eng_item(200, LUID_RTX_4080, 0, 0, "3D", 40.0),
    ];

    let adapters = aggregate_gpu_engines(&items);
    assert_eq!(adapters.len(), 1);
    let gpu = &adapters[0];
    assert_eq!(gpu.luid, LUID_RTX_4080);
    assert!((gpu.util_3d_pct - 80.0).abs() < 1e-4);
    assert!((gpu.util_max_pct - 80.0).abs() < 1e-4);
}

#[test]
fn same_engine_sum_over_100_clamps_to_100() {
    let items = vec![
        eng_item(100, LUID_RTX_4080, 0, 0, "3D", 65.0),
        eng_item(200, LUID_RTX_4080, 0, 0, "3D", 55.0),
        eng_item(300, LUID_RTX_4080, 0, 0, "3D", 20.0),
    ];

    let adapters = aggregate_gpu_engines(&items);
    assert_eq!(adapters.len(), 1);
    assert_eq!(adapters[0].util_3d_pct, 100.0);
    assert_eq!(adapters[0].util_max_pct, 100.0);
}

#[test]
fn different_engines_take_max_never_sum() {
    // 3D = 80%, Copy = 60% -> util_3d_pct == 80.0, util_max_pct == 80.0 (NOT 140.0!)
    let items = vec![
        eng_item(100, LUID_RTX_4080, 0, 0, "3D", 80.0),
        eng_item(200, LUID_RTX_4080, 0, 1, "Copy", 60.0),
    ];

    let adapters = aggregate_gpu_engines(&items);
    assert_eq!(adapters.len(), 1);
    let gpu = &adapters[0];
    assert!((gpu.util_3d_pct - 80.0).abs() < 1e-4);
    assert!((gpu.util_max_pct - 80.0).abs() < 1e-4);
    assert_eq!(gpu.engines.len(), 2);

    // Converse: 3D = 25%, VideoDecode = 75% -> util_3d_pct == 25.0, util_max_pct == 75.0 (NOT 100.0!)
    let items2 = vec![
        eng_item(100, LUID_RTX_4080, 0, 0, "3d", 25.0),
        eng_item(200, LUID_RTX_4080, 0, 2, "VideoDecode", 75.0),
    ];
    let adapters2 = aggregate_gpu_engines(&items2);
    assert_eq!(adapters2.len(), 1);
    assert!((adapters2[0].util_3d_pct - 25.0).abs() < 1e-4);
    assert!((adapters2[0].util_max_pct - 75.0).abs() < 1e-4);
}

#[test]
fn multiple_physical_instances_of_same_eng_type_take_max() {
    // Copy engine 1: PID 10 (20%) + PID 20 (15%) = 35%
    // Copy engine 2: PID 30 (55%) = 55%
    // Stage 2 for eng_type "Copy" must take max(35, 55) = 55%, NOT 90%.
    let items = vec![
        eng_item(10, LUID_RTX_4080, 0, 1, "Copy", 20.0),
        eng_item(20, LUID_RTX_4080, 0, 1, "Copy", 15.0),
        eng_item(30, LUID_RTX_4080, 0, 2, "Copy", 55.0),
    ];

    let adapters = aggregate_gpu_engines(&items);
    assert_eq!(adapters.len(), 1);
    let copy = adapters[0]
        .engines
        .iter()
        .find(|e| e.eng_type == "Copy")
        .expect("Copy engine should exist");
    assert!((copy.util_pct - 55.0).abs() < 1e-4);
    assert_eq!(adapters[0].util_3d_pct, 0.0);
    assert!((adapters[0].util_max_pct - 55.0).abs() < 1e-4);
}

#[test]
fn dual_luid_strictly_separated_and_active_index_selects_busier_card() {
    let cache = dual_gpu_dxgi_cache();

    // Case 1: RTX 4080 busy (72% = 40% + 32%), AMD 610M light (12%)
    let calls = Arc::new(AtomicUsize::new(0));
    let mut nvml = NvmlBridge::with_backend(Box::new(MockNvmlBackend::new(
        Arc::clone(&calls),
        64,
        115.5,
    )));
    let engine_items = vec![
        eng_item(100, LUID_RTX_4080, 0, 0, "3D", 40.0),
        eng_item(101, LUID_RTX_4080, 0, 0, "3D", 32.0),
        eng_item(200, LUID_AMD_610M, 0, 0, "3D", 12.0),
    ];
    let mem_items = vec![
        mem_item(LUID_RTX_4080, 0, 6 * GIB),
        mem_item(LUID_AMD_610M, 0, 512 * MIB),
    ];

    let metrics = build_gpu_metrics(
        &engine_items,
        &mem_items,
        &cache,
        &mut nvml,
        NvmlPolicy::OnActive,
        true,
    )
    .expect("dual-GPU metrics should be present");

    assert_eq!(metrics.adapters.len(), 2);
    let active = &metrics.adapters[metrics.active_index];
    assert_eq!(active.luid, LUID_RTX_4080);
    assert_eq!(active.name, "NVIDIA GeForce RTX 4080 Laptop GPU");
    assert!((active.util_3d_pct - 72.0).abs() < 1e-4);
    assert_eq!(active.vram_used_bytes, 6 * GIB);
    assert_eq!(active.vram_total_bytes, 16 * GIB);
    assert_eq!(
        active.nvml,
        NvmlStatus::Active {
            temp_c: 64,
            power_w: 115.5,
        }
    );

    let igpu = metrics
        .adapters
        .iter()
        .find(|a| a.luid == LUID_AMD_610M)
        .expect("AMD 610M should be present");
    assert!((igpu.util_3d_pct - 12.0).abs() < 1e-4);
    assert_eq!(igpu.vram_used_bytes, 512 * MIB);
    assert_eq!(igpu.vram_total_bytes, 2 * GIB);
    assert_eq!(igpu.nvml, NvmlStatus::Unavailable);
    // NVML called only once (for NVIDIA), never for AMD.
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Case 2: RTX 4080 idle (0%), AMD 610M driving desktop (14%) -> active_index switches to AMD 610M
    let engine_items_igpu = vec![
        eng_item(100, LUID_RTX_4080, 0, 0, "3D", 0.0),
        eng_item(200, LUID_AMD_610M, 0, 0, "3D", 14.0),
    ];
    let metrics2 = build_gpu_metrics(
        &engine_items_igpu,
        &mem_items,
        &cache,
        &mut nvml,
        NvmlPolicy::OnActive,
        true,
    )
    .expect("dual-GPU metrics should be present");

    let active2 = &metrics2.adapters[metrics2.active_index];
    assert_eq!(active2.luid, LUID_AMD_610M);
    assert!((active2.util_3d_pct - 14.0).abs() < 1e-4);

    let dgpu2 = metrics2
        .adapters
        .iter()
        .find(|a| a.luid == LUID_RTX_4080)
        .expect("RTX 4080 should be present");
    assert_eq!(dgpu2.nvml, NvmlStatus::Sleeping);
    // NVML was NOT called again while RTX 4080 is idle.
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn active_index_tie_prefers_larger_dedicated_vram() {
    let adapters = vec![
        GpuAdapterMetrics {
            luid: LUID_AMD_610M,
            name: "AMD Radeon(TM) 610M".to_string(),
            util_3d_pct: 20.0,
            util_max_pct: 20.0,
            vram_total_bytes: 2 * GIB,
            ..Default::default()
        },
        GpuAdapterMetrics {
            luid: LUID_RTX_4080,
            name: "NVIDIA GeForce RTX 4080 Laptop GPU".to_string(),
            util_3d_pct: 20.0,
            util_max_pct: 20.0,
            vram_total_bytes: 16 * GIB,
            ..Default::default()
        },
    ];

    assert_eq!(select_active_adapter(&adapters), 1);
}

#[test]
fn nvml_on_active_never_wakes_sleeping_gpu() {
    let cache = dual_gpu_dxgi_cache();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut nvml =
        NvmlBridge::with_backend(Box::new(MockNvmlBackend::new(Arc::clone(&calls), 58, 45.0)));

    // RTX 4080 at 0.0% utilization on slow_tick=true -> MUST NOT call NVML, returns Sleeping.
    let idle_items = vec![
        eng_item(100, LUID_RTX_4080, 0, 0, "3D", 0.0),
        eng_item(200, LUID_AMD_610M, 0, 0, "3D", 8.0),
    ];
    let m1 = build_gpu_metrics(
        &idle_items,
        &[],
        &cache,
        &mut nvml,
        NvmlPolicy::OnActive,
        true,
    )
    .expect("metrics should exist");
    let rtx = m1
        .adapters
        .iter()
        .find(|a| a.luid == LUID_RTX_4080)
        .expect("RTX 4080 present");
    assert_eq!(rtx.nvml, NvmlStatus::Sleeping);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Boundary check: util_max_pct == 0.5 is still <= 0.5 -> still Sleeping, 0 NVML calls.
    let boundary_items = vec![eng_item(100, LUID_RTX_4080, 0, 0, "3D", 0.5)];
    let m2 = build_gpu_metrics(
        &boundary_items,
        &[],
        &cache,
        &mut nvml,
        NvmlPolicy::OnActive,
        true,
    )
    .expect("metrics should exist");
    let rtx2 = m2
        .adapters
        .iter()
        .find(|a| a.luid == LUID_RTX_4080)
        .expect("RTX 4080 present");
    assert_eq!(rtx2.nvml, NvmlStatus::Sleeping);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Active (0.6% > 0.5%) on slow_tick=true -> queries NVML once.
    let active_items = vec![eng_item(100, LUID_RTX_4080, 0, 0, "3D", 0.6)];
    let m3 = build_gpu_metrics(
        &active_items,
        &[],
        &cache,
        &mut nvml,
        NvmlPolicy::OnActive,
        true,
    )
    .expect("metrics should exist");
    let rtx3 = m3
        .adapters
        .iter()
        .find(|a| a.luid == LUID_RTX_4080)
        .expect("RTX 4080 present");
    assert_eq!(
        rtx3.nvml,
        NvmlStatus::Active {
            temp_c: 58,
            power_w: 45.0,
        }
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Active on fast tick (slow_tick=false) -> does NOT call NVML again, retains cached Active.
    let m4 = build_gpu_metrics(
        &active_items,
        &[],
        &cache,
        &mut nvml,
        NvmlPolicy::OnActive,
        false,
    )
    .expect("metrics should exist");
    let rtx4 = m4
        .adapters
        .iter()
        .find(|a| a.luid == LUID_RTX_4080)
        .expect("RTX 4080 present");
    assert_eq!(
        rtx4.nvml,
        NvmlStatus::Active {
            temp_c: 58,
            power_w: 45.0,
        }
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn nvml_policy_off_and_always_behave_as_specified() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut nvml = NvmlBridge::with_backend(Box::new(MockNvmlBackend::new(
        Arc::clone(&calls),
        70,
        125.0,
    )));

    // Policy Off: never calls NVML even when busy and slow_tick=true.
    let r_off = nvml.poll(
        LUID_RTX_4080,
        "NVIDIA GeForce RTX 4080 Laptop GPU",
        95.0,
        NvmlPolicy::Off,
        true,
    );
    assert_eq!(r_off.status, NvmlStatus::Unavailable);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Policy Always: calls NVML on slow_tick=true even when util_max_pct == 0.0.
    let r_always = nvml.poll(
        LUID_RTX_4080,
        "NVIDIA GeForce RTX 4080 Laptop GPU",
        0.0,
        NvmlPolicy::Always,
        true,
    );
    assert_eq!(
        r_always.status,
        NvmlStatus::Active {
            temp_c: 70,
            power_w: 125.0,
        }
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Policy Always on fast tick: reuses cached Active without another NVML call.
    let r_fast = nvml.poll(
        LUID_RTX_4080,
        "NVIDIA GeForce RTX 4080 Laptop GPU",
        0.0,
        NvmlPolicy::Always,
        false,
    );
    assert_eq!(
        r_fast.status,
        NvmlStatus::Active {
            temp_c: 70,
            power_w: 125.0,
        }
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn empty_gpu_counters_return_none_no_fake_zero() {
    let cache = dual_gpu_dxgi_cache();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut nvml =
        NvmlBridge::with_backend(Box::new(MockNvmlBackend::new(Arc::clone(&calls), 50, 30.0)));

    let res = build_gpu_metrics(&[], &[], &cache, &mut nvml, NvmlPolicy::OnActive, true);
    assert!(res.is_none(), "missing GPU data must return None");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn gpu_dedicated_memory_maps_by_luid() {
    let mem = aggregate_gpu_memory(&[
        mem_item(LUID_RTX_4080, 0, 4 * GIB),
        mem_item(LUID_AMD_610M, 0, 768 * MIB),
        WildcardItem {
            instance_name: "malformed_instance".to_string(),
            value: 999.0,
        },
    ]);

    assert_eq!(mem.len(), 2);
    assert_eq!(mem.get(&LUID_RTX_4080), Some(&(4 * GIB)));
    assert_eq!(mem.get(&LUID_AMD_610M), Some(&(768 * MIB)));
}

#[test]
fn disk_busy_pct_clamps_to_0_through_100() {
    assert_eq!(clamp_disk_busy_pct(152.7), 100.0);
    assert_eq!(clamp_disk_busy_pct(100.0), 100.0);
    assert_eq!(clamp_disk_busy_pct(34.5), 34.5);
    assert_eq!(clamp_disk_busy_pct(0.0), 0.0);
    assert_eq!(clamp_disk_busy_pct(-12.3), 0.0);
    assert_eq!(clamp_disk_busy_pct(f64::NAN), 0.0);
    assert_eq!(clamp_disk_busy_pct(f64::INFINITY), 0.0);
    assert_eq!(clamp_disk_busy_pct(f64::NEG_INFINITY), 0.0);

    let clamped = build_disk_metrics(Some(240.0), Some(1024.0), Some(-50.0), Some(2.5));
    assert_eq!(clamped.busy_pct, 100.0);
    assert_eq!(clamped.read_bps, 1024.0);
    assert_eq!(clamped.write_bps, 0.0);
    assert!((clamped.queue_len - 2.5).abs() < 1e-5);

    let missing = build_disk_metrics(None, None, None, None);
    assert_eq!(missing.busy_pct, 0.0);
    assert_eq!(missing.read_bps, 0.0);
    assert_eq!(missing.write_bps, 0.0);
    assert_eq!(missing.queue_len, 0.0);
}

#[test]
fn live_pdh_disk_and_gpu_collectors_smoke_without_waking_dgpu() {
    let mut pdh = PdhQuery::new().expect("PdhOpenQueryW should succeed");
    let disk = DiskCollector::new(&mut pdh);
    let mut gpu = GpuCollector::new(&mut pdh);

    // Prime baseline, pause briefly, collect a second sample.
    pdh.collect().expect("initial PdhCollectQueryData");
    std::thread::sleep(std::time::Duration::from_millis(60));
    pdh.collect().expect("second PdhCollectQueryData");

    let disk_m = disk.sample(&pdh);
    assert!((0.0..=100.0).contains(&disk_m.busy_pct));
    assert!(disk_m.read_bps >= 0.0 && disk_m.read_bps.is_finite());
    assert!(disk_m.write_bps >= 0.0 && disk_m.write_bps.is_finite());
    assert!(disk_m.queue_len >= 0.0 && disk_m.queue_len.is_finite());

    // Use NvmlPolicy::Off so automated tests never touch nvml.dll or wake a sleeping dGPU.
    if let Some(gpu_m) = gpu.sample(&pdh, NvmlPolicy::Off, true) {
        assert!(!gpu_m.adapters.is_empty());
        assert!(gpu_m.active_index < gpu_m.adapters.len());
        for adapter in &gpu_m.adapters {
            assert!((0.0..=100.0).contains(&adapter.util_3d_pct));
            assert!((0.0..=100.0).contains(&adapter.util_max_pct));
            assert!(adapter.util_max_pct + 1e-4 >= adapter.util_3d_pct);
            assert_eq!(adapter.nvml, NvmlStatus::Unavailable);
        }
    }
}
