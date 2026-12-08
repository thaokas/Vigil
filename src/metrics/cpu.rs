use std::mem::size_of;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use windows::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessorPerformanceInformation,
};
use windows::Win32::Foundation::{FILETIME, STATUS_INFO_LENGTH_MISMATCH, STATUS_SUCCESS};
use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::metrics::pdh::{CounterHandle, PdhQuery};
use crate::metrics::CpuMetrics;
use crate::util::saturating_delta_u64;

const PATH_CPU_UTILITY: &str = r"\Processor Information(_Total)\% Processor Utility";
const PATH_CPU_FREQ: &str = r"\Processor Information(_Total)\Processor Frequency";
const PATH_CPU_PERF: &str = r"\Processor Information(_Total)\% Processor Performance";

const MAX_HEATMAP_CORES: usize = 64;
const NT_QUERY_MAX_RETRIES: usize = 2;

/// Win32 ABI layout of `SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION` (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct RawProcessorPerfInfo {
    idle_time: i64,
    kernel_time: i64,
    user_time: i64,
    dpc_time: i64,
    interrupt_time: i64,
    interrupt_count: u32,
}

const _: () = assert!(size_of::<RawProcessorPerfInfo>() == 48);

/// Cumulative 100 ns CPU time counters for a single logical processor (or system total).
///
/// Matches Windows `SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION` / `GetSystemTimes` semantics:
/// **`kernel` already includes `idle`**.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

#[derive(Debug, Error)]
pub enum CpuError {
    #[error(
        "failed to query CPU times via NtQuerySystemInformation (0x{ntstatus:08X}) and GetSystemTimes fallback: {fallback}"
    )]
    QueryFailed { ntstatus: u32, fallback: String },
    #[error("OS returned zero logical processors")]
    NoProcessors,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaselineSource {
    PerCore,
    SystemTotalFallback,
}

#[derive(Clone, Debug)]
struct Baseline {
    source: BaselineSource,
    times: Vec<CoreTimes>,
}

/// CPU metrics collector combining `NtQuerySystemInformation(SystemProcessorPerformanceInformation)`
/// (with `GetSystemTimes` fallback) and shared PDH counters for Utility and real-time frequency.
#[derive(Debug)]
pub struct CpuCollector {
    prev: Option<Baseline>,
    scratch: Vec<RawProcessorPerfInfo>,
    h_utility: Option<CounterHandle>,
    h_freq: Option<CounterHandle>,
    h_perf: Option<CounterHandle>,
}

impl CpuCollector {
    /// Registers the 3 English CPU counters on the shared [`PdhQuery`].
    ///
    /// Registration failures are logged and degraded gracefully so overall CPU sampling is never blocked.
    pub fn new(pdh: &mut PdhQuery) -> Self {
        let h_utility = register_optional_counter(pdh, PATH_CPU_UTILITY);
        let h_freq = register_optional_counter(pdh, PATH_CPU_FREQ);
        let h_perf = register_optional_counter(pdh, PATH_CPU_PERF);

        let initial_cap = detected_logical_processors().clamp(1, 256);

        Self {
            prev: None,
            scratch: vec![RawProcessorPerfInfo::default(); initial_cap],
            h_utility,
            h_freq,
            h_perf,
        }
    }

    /// Resets the differential baseline (e.g. after sleep/wake or pause/resume).
    ///
    /// The next [`Self::sample`] call will establish a fresh baseline and return `Ok(None)`.
    pub fn reset_baseline(&mut self) {
        self.prev = None;
    }

    /// Samples CPU utilization, per-core heatmap, PDH Utility, and effective real-time frequency.
    ///
    /// Assumes the caller has already invoked `pdh.collect()` for the current frame.
    /// Returns `Ok(None)` on the first frame (or the first frame after [`Self::reset_baseline`]).
    pub fn sample(&mut self, pdh: &PdhQuery) -> Result<Option<CpuMetrics>, CpuError> {
        let (source, cur_times) = self.query_times()?;

        let Some(prev) = &self.prev else {
            self.prev = Some(Baseline {
                source,
                times: cur_times,
            });
            return Ok(None);
        };

        if prev.source != source || prev.times.len() != cur_times.len() {
            self.prev = Some(Baseline {
                source,
                times: cur_times,
            });
            return Ok(None);
        }

        let utility_pct = read_optional_f64(pdh, self.h_utility, PATH_CPU_UTILITY);
        let base_mhz = read_optional_f64(pdh, self.h_freq, PATH_CPU_FREQ);
        let perf_pct = read_optional_f64(pdh, self.h_perf, PATH_CPU_PERF);

        let metrics = match source {
            BaselineSource::PerCore => {
                compute_cpu_metrics(&prev.times, &cur_times, utility_pct, base_mhz, perf_pct)
            }
            BaselineSource::SystemTotalFallback => {
                let mut m =
                    compute_cpu_metrics(&prev.times, &cur_times, utility_pct, base_mhz, perf_pct);
                if let Some(ref mut metrics) = m {
                    metrics.per_core = [0.0; MAX_HEATMAP_CORES];
                    metrics.core_count = 0;
                }
                m
            }
        };

        self.prev = Some(Baseline {
            source,
            times: cur_times,
        });

        Ok(metrics)
    }

    fn query_times(&mut self) -> Result<(BaselineSource, Vec<CoreTimes>), CpuError> {
        match self.query_per_core_nt() {
            Ok(times) if !times.is_empty() => Ok((BaselineSource::PerCore, times)),
            Ok(_) => self.query_fallback_system_times(0),
            Err(ntstatus) => {
                log::warn!(
                    "NtQuerySystemInformation(SystemProcessorPerformanceInformation) failed with 0x{ntstatus:08X}; falling back to GetSystemTimes"
                );
                self.query_fallback_system_times(ntstatus)
            }
        }
    }

    fn query_per_core_nt(&mut self) -> Result<Vec<CoreTimes>, u32> {
        let elem_size = size_of::<RawProcessorPerfInfo>();
        if self.scratch.is_empty() {
            self.scratch.resize(1, RawProcessorPerfInfo::default());
        }

        for attempt in 0..=NT_QUERY_MAX_RETRIES {
            let buf_bytes =
                u32::try_from(self.scratch.len().saturating_mul(elem_size)).unwrap_or(u32::MAX);
            let mut return_len: u32 = 0;

            // SAFETY: `self.scratch` is a valid, aligned writable slice of `buf_bytes` bytes;
            // `return_len` is a valid mutable out pointer.
            let status = unsafe {
                NtQuerySystemInformation(
                    SystemProcessorPerformanceInformation,
                    self.scratch.as_mut_ptr().cast(),
                    buf_bytes,
                    &mut return_len,
                )
            };

            if status == STATUS_SUCCESS {
                let count = (return_len as usize / elem_size).min(self.scratch.len());
                let times = self.scratch[..count]
                    .iter()
                    .map(|info| CoreTimes {
                        idle: info.idle_time.max(0) as u64,
                        kernel: info.kernel_time.max(0) as u64,
                        user: info.user_time.max(0) as u64,
                    })
                    .collect();
                return Ok(times);
            }

            if status == STATUS_INFO_LENGTH_MISMATCH && attempt < NT_QUERY_MAX_RETRIES {
                let needed = if return_len as usize >= elem_size {
                    (return_len as usize).div_ceil(elem_size)
                } else {
                    self.scratch.len().saturating_mul(2).max(1)
                };
                self.scratch.resize(
                    needed.max(self.scratch.len() + 1),
                    RawProcessorPerfInfo::default(),
                );
                continue;
            }

            return Err(status.0 as u32);
        }

        Err(STATUS_INFO_LENGTH_MISMATCH.0 as u32)
    }

    fn query_fallback_system_times(
        &self,
        ntstatus: u32,
    ) -> Result<(BaselineSource, Vec<CoreTimes>), CpuError> {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();

        // SAFETY: Valid mutable pointers passed to `GetSystemTimes`.
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.map_err(
            |e| CpuError::QueryFailed {
                ntstatus,
                fallback: e.to_string(),
            },
        )?;

        Ok((
            BaselineSource::SystemTotalFallback,
            vec![CoreTimes {
                idle: filetime_to_u64(idle),
                kernel: filetime_to_u64(kernel),
                user: filetime_to_u64(user),
            }],
        ))
    }
}

/// Computes CPU utilization percentage `[0.0, 100.0]` for a single core between `prev` and `cur`.
///
/// `KernelTime` already includes `IdleTime`, so total elapsed time is `d_kernel + d_user`
/// (never adding `d_idle`). Zero deltas and counter wraparounds safely yield `0.0`.
pub fn compute_core_pct(prev: CoreTimes, cur: CoreTimes) -> f32 {
    let d_idle = saturating_delta_u64(cur.idle, prev.idle);
    let d_kernel = saturating_delta_u64(cur.kernel, prev.kernel);
    let d_user = saturating_delta_u64(cur.user, prev.user);
    let d_total = d_kernel.saturating_add(d_user);

    if d_total == 0 {
        return 0.0;
    }

    let pct = 100.0 * (1.0 - (d_idle as f64) / (d_total as f64));
    pct.clamp(0.0, 100.0) as f32
}

/// Computes effective real-time CPU frequency in GHz from nominal base frequency (MHz)
/// and PDH `% Processor Performance`.
///
/// Formula: `base_mhz * (perf_pct / 100.0) / 1000.0`.
pub fn compute_effective_freq_ghz(base_mhz: f64, perf_pct: f64) -> f32 {
    if !base_mhz.is_finite() || !perf_pct.is_finite() || base_mhz <= 0.0 || perf_pct <= 0.0 {
        return 0.0;
    }
    (base_mhz * (perf_pct / 100.0) / 1000.0) as f32
}

/// Pure assembly helper computing [`CpuMetrics`] from per-core baseline/current counters
/// and optional PDH readings.
///
/// - `total_pct` is computed by aggregating `d_idle` and `d_total` across all logical cores
///   before division (avoiding per-core rounding drift).
/// - `per_core` stores up to 64 logical cores with `core_count = min(n, 64)`.
/// - `utility_pct` is preserved un-clamped (may exceed `100.0` under turbo boost).
/// - `freq_ghz` falls back to `base_freq_ghz` when `perf_pct` is missing or non-positive.
pub fn compute_cpu_metrics(
    prev_cores: &[CoreTimes],
    cur_cores: &[CoreTimes],
    utility_pct: Option<f64>,
    base_mhz: Option<f64>,
    perf_pct: Option<f64>,
) -> Option<CpuMetrics> {
    if prev_cores.is_empty() || prev_cores.len() != cur_cores.len() {
        return None;
    }

    let mut per_core = [0.0f32; MAX_HEATMAP_CORES];
    let core_count = cur_cores.len().min(MAX_HEATMAP_CORES);

    let mut sum_idle: u128 = 0;
    let mut sum_total: u128 = 0;

    for (idx, (&prev, &cur)) in prev_cores.iter().zip(cur_cores.iter()).enumerate() {
        let d_idle = saturating_delta_u64(cur.idle, prev.idle);
        let d_kernel = saturating_delta_u64(cur.kernel, prev.kernel);
        let d_user = saturating_delta_u64(cur.user, prev.user);

        sum_idle = sum_idle.saturating_add(d_idle as u128);
        sum_total = sum_total
            .saturating_add(d_kernel as u128)
            .saturating_add(d_user as u128);

        if idx < core_count {
            per_core[idx] = compute_core_pct(prev, cur);
        }
    }

    let total_pct = if sum_total == 0 {
        0.0
    } else {
        (100.0 * (1.0 - (sum_idle as f64) / (sum_total as f64))).clamp(0.0, 100.0) as f32
    };

    // Preserve Utility values > 100% (turbo boost scaling); never clamp upper bound.
    let utility_pct = utility_pct
        .filter(|v| v.is_finite())
        .map(|v| v.max(0.0) as f32);

    let valid_base_mhz = base_mhz.filter(|v| v.is_finite() && *v > 0.0);
    let base_freq_ghz = valid_base_mhz.map(|mhz| (mhz / 1000.0) as f32);

    let freq_ghz = match (
        valid_base_mhz,
        perf_pct.filter(|v| v.is_finite() && *v > 0.0),
    ) {
        (Some(base), Some(perf)) => Some(compute_effective_freq_ghz(base, perf)),
        (Some(_), None) => base_freq_ghz,
        (None, _) => None,
    };

    Some(CpuMetrics {
        total_pct,
        utility_pct,
        freq_ghz,
        base_freq_ghz,
        per_core,
        core_count: core_count as u8,
    })
}

fn register_optional_counter(pdh: &mut PdhQuery, path: &str) -> Option<CounterHandle> {
    match pdh.add_english_counter(path) {
        Ok(handle) => Some(handle),
        Err(err) => {
            log::warn!("CPU PDH counter registration failed for '{path}': {err}");
            None
        }
    }
}

fn read_optional_f64(pdh: &PdhQuery, handle: Option<CounterHandle>, path: &str) -> Option<f64> {
    let handle = handle?;
    match pdh.get_f64(handle) {
        Ok(val) => val,
        Err(err) => {
            log::debug!("CPU PDH counter read failed for '{path}': {err}");
            None
        }
    }
}

#[inline]
fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn detected_logical_processors() -> usize {
    let mut info = SYSTEM_INFO::default();
    // SAFETY: `info` is a valid mutable out pointer.
    unsafe { GetSystemInfo(&mut info) };
    info.dwNumberOfProcessors as usize
}
