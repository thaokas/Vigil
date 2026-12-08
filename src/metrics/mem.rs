use std::mem::size_of;

use thiserror::Error;
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::metrics::MemMetrics;

#[derive(Debug, Error)]
pub enum MemError {
    #[error("GlobalMemoryStatusEx failed: {0}")]
    GlobalMemoryStatus(windows::core::Error),
    #[error("GetPerformanceInfo failed: {0}")]
    PerformanceInfo(windows::core::Error),
}

/// System memory collector reading physical usage (`GlobalMemoryStatusEx`)
/// and OS commit counters (`GetPerformanceInfo`).
#[derive(Clone, Copy, Debug, Default)]
pub struct MemCollector;

impl MemCollector {
    pub fn new() -> Self {
        Self
    }

    /// Reads physical total/used/available bytes and system commit/commit-limit bytes.
    ///
    /// Process-level aggregates (`private_ws_sum`, `working_set_sum`, `private_commit_sum`)
    /// are initialized to `0` and backfilled by the sampler from `ProcCollector`.
    pub fn sample(&self) -> Result<MemMetrics, MemError> {
        let mut ms = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `ms.dwLength` is set to the exact struct size and `ms` is a valid mutable pointer.
        unsafe { GlobalMemoryStatusEx(&mut ms) }.map_err(MemError::GlobalMemoryStatus)?;

        let mut pi = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: `pi.cb` is set to the exact struct size and `pi` is a valid mutable pointer.
        unsafe { GetPerformanceInfo(&mut pi, pi.cb) }.map_err(MemError::PerformanceInfo)?;

        Ok(compute_mem_metrics(
            ms.ullTotalPhys,
            ms.ullAvailPhys,
            pi.CommitTotal,
            pi.CommitLimit,
            pi.PageSize,
        ))
    }
}

/// Pure function assembling [`MemMetrics`] from raw `GlobalMemoryStatusEx` and
/// `GetPerformanceInfo` values.
///
/// - `phys_used = total_phys.saturating_sub(avail_phys)`
/// - `commit = commit_total_pages * page_size`
/// - `commit_limit = commit_limit_pages * page_size`
/// - Process sums (`private_ws_sum`, `working_set_sum`, `private_commit_sum`) default to `0`.
pub fn compute_mem_metrics(
    total_phys: u64,
    avail_phys: u64,
    commit_total_pages: usize,
    commit_limit_pages: usize,
    page_size: usize,
) -> MemMetrics {
    let page_size_u64 = page_size as u64;
    let phys_used = total_phys.saturating_sub(avail_phys);
    let commit = (commit_total_pages as u64).saturating_mul(page_size_u64);
    let commit_limit = (commit_limit_pages as u64).saturating_mul(page_size_u64);

    MemMetrics {
        phys_used,
        phys_total: total_phys,
        avail: avail_phys,
        commit,
        commit_limit,
        private_ws_sum: 0,
        working_set_sum: 0,
        private_commit_sum: 0,
    }
}
