use std::collections::HashMap;
use std::mem::{offset_of, size_of};
use std::ptr;

use thiserror::Error;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows::Win32::Foundation::{STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING};

use crate::config::{ProcConfig, ProcSortBy};
use crate::metrics::ProcRow;
use crate::util::saturating_delta_u64;

/// Initial 8-byte-aligned buffer size for `NtQuerySystemInformation(SystemProcessInformation)`: 256 KiB.
const INITIAL_BUF_BYTES: usize = 256 * 1024;
/// Extra headroom added to `return_length` when growing on `STATUS_INFO_LENGTH_MISMATCH`: 64 KiB.
const GROW_HEADROOM_BYTES: usize = 64 * 1024;
/// Maximum number of buffer growth retries after `STATUS_INFO_LENGTH_MISMATCH`.
const MAX_GROW_RETRIES: usize = 5;
/// Hard safety cap on buffer allocation (64 MiB).
const MAX_BUF_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum ProcError {
    #[error(
        "NtQuerySystemInformation(SystemProcessInformation) failed with NTSTATUS 0x{status:08X}"
    )]
    NtQuery { status: u32 },
    #[error(
        "NtQuerySystemInformation buffer still too small after {retries} retries (return_length={return_length})"
    )]
    BufferExhausted { retries: usize, return_length: u32 },
}

/// Output of a single process scan: Top-N rows plus all-process memory totals.
#[derive(Clone, Debug, Default)]
pub struct ProcScanOutput {
    pub top: Vec<ProcRow>,
    pub private_ws_sum: u64,
    pub working_set_sum: u64,
    pub private_commit_sum: u64,
}

/// Per-process sample fed into [`build_proc_output`] for aggregation, sorting, and totals.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawProcSample {
    pub pid: u32,
    pub create_time: i64,
    pub name: String,
    pub private_ws_bytes: u64,
    pub working_set_bytes: u64,
    pub private_commit_bytes: u64,
    pub cpu_pct: f32,
    pub access_limited: bool,
}

/// Raw snapshot entry parsed directly from `SYSTEM_PROCESS_INFORMATION` before CPU diffing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawProcEntry {
    pub pid: u32,
    pub create_time: i64,
    pub name: String,
    /// Cumulative `KernelTime + UserTime` in 100-nanosecond intervals.
    pub cpu_time_100ns: u64,
    pub private_ws_bytes: u64,
    pub working_set_bytes: u64,
    pub private_commit_bytes: u64,
    pub access_limited: bool,
}

/// Native x86_64 Windows `SYSTEM_PROCESS_INFORMATION` layout (Vista/7/10/11).
///
/// The public `winternl.h` definition hides `WorkingSetPrivateSize`, `CreateTime`, `UserTime`,
/// and `KernelTime` inside `Reserved1: [u8; 48]`; this layout matches the real NT kernel ABI.
#[repr(C)]
#[derive(Clone, Copy)]
struct SystemProcessInformationNative {
    next_entry_offset: u32,
    number_of_threads: u32,
    working_set_private_size: i64,
    hard_fault_count: u32,
    number_of_threads_high_watermark: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UNICODE_STRING,
    base_priority: i32,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
    handle_count: u32,
    session_id: u32,
    unique_process_key: usize,
    peak_virtual_size: usize,
    virtual_size: usize,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_page_count: usize,
    read_operation_count: i64,
    write_operation_count: i64,
    other_operation_count: i64,
    read_transfer_count: i64,
    write_transfer_count: i64,
    other_transfer_count: i64,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<SystemProcessInformationNative>() == 0x100);
    assert!(offset_of!(SystemProcessInformationNative, next_entry_offset) == 0x00);
    assert!(offset_of!(SystemProcessInformationNative, working_set_private_size) == 0x08);
    assert!(offset_of!(SystemProcessInformationNative, create_time) == 0x20);
    assert!(offset_of!(SystemProcessInformationNative, user_time) == 0x28);
    assert!(offset_of!(SystemProcessInformationNative, kernel_time) == 0x30);
    assert!(offset_of!(SystemProcessInformationNative, image_name) == 0x38);
    assert!(offset_of!(SystemProcessInformationNative, unique_process_id) == 0x50);
    assert!(offset_of!(SystemProcessInformationNative, working_set_size) == 0x90);
    assert!(offset_of!(SystemProcessInformationNative, pagefile_usage) == 0xB8);
    assert!(offset_of!(SystemProcessInformationNative, private_page_count) == 0xC8);
};

/// Process table collector using `NtQuerySystemInformation(SystemProcessInformation)`.
///
/// Maintains a `(PID, CreateTime)`-keyed CPU time table to prevent false spikes when the OS
/// recycles a PID, and reuses an 8-byte-aligned `Vec<u64>` query buffer across ticks.
#[derive(Debug)]
pub struct ProcCollector {
    prev_cpu: HashMap<(u32, i64), u64>,
    last_ts: Option<f64>,
    logical_cores: u32,
    buf: Vec<u64>,
}

impl ProcCollector {
    pub fn new(logical_cores: u32) -> Self {
        Self {
            prev_cpu: HashMap::new(),
            last_ts: None,
            logical_cores: logical_cores.max(1),
            buf: Vec::new(),
        }
    }

    /// Clears the CPU delta baseline (e.g., after sleep/resume or pause/resume).
    pub fn reset_baseline(&mut self) {
        self.prev_cpu.clear();
        self.last_ts = None;
    }

    /// Queries all processes via a single `NtQuerySystemInformation` syscall, computes
    /// PID-reuse-safe CPU percentages, and produces the Top-N output plus all-process totals.
    pub fn sample(&mut self, cfg: &ProcConfig, now_qpc: f64) -> Result<ProcScanOutput, ProcError> {
        let entries = query_system_processes(&mut self.buf)?;
        Ok(self.sample_from_entries(&entries, cfg, now_qpc))
    }

    /// Pure CPU-diffing + aggregation step operating on pre-parsed [`RawProcEntry`] items.
    ///
    /// Exposed for deterministic tests (PID reuse, baseline reset, exited-process pruning).
    pub fn sample_from_entries(
        &mut self,
        entries: &[RawProcEntry],
        cfg: &ProcConfig,
        now_qpc: f64,
    ) -> ProcScanOutput {
        let valid_dt = self
            .last_ts
            .map(|prev| now_qpc - prev)
            .filter(|&dt| dt.is_finite() && dt > 0.0);

        let denom = valid_dt.map(|dt| dt * 1.0e7 * (self.logical_cores as f64));

        let mut next_cpu: HashMap<(u32, i64), u64> = HashMap::with_capacity(entries.len());
        let mut samples: Vec<RawProcSample> = Vec::with_capacity(entries.len());

        for entry in entries {
            // Skip System Idle Process (PID 0) so idle CPU time is never counted as a busy process.
            if entry.pid == 0 {
                continue;
            }

            let key = (entry.pid, entry.create_time);
            let cpu_pct = match (denom, self.prev_cpu.get(&key)) {
                (Some(d), Some(&prev_100ns)) if d > 0.0 => {
                    let delta = saturating_delta_u64(entry.cpu_time_100ns, prev_100ns);
                    (((delta as f64) / d) * 100.0).clamp(0.0, 100.0) as f32
                }
                _ => 0.0,
            };

            next_cpu.insert(key, entry.cpu_time_100ns);
            samples.push(RawProcSample {
                pid: entry.pid,
                create_time: entry.create_time,
                name: entry.name.clone(),
                private_ws_bytes: entry.private_ws_bytes,
                working_set_bytes: entry.working_set_bytes,
                private_commit_bytes: entry.private_commit_bytes,
                cpu_pct,
                access_limited: entry.access_limited,
            });
        }

        // Replace previous map with live processes only, preventing unbounded memory growth.
        self.prev_cpu = next_cpu;
        self.last_ts = Some(now_qpc);

        build_proc_output(&samples, cfg)
    }

    /// Returns the number of tracked `(PID, CreateTime)` baseline entries (for testing leak-free pruning).
    pub fn tracked_baseline_count(&self) -> usize {
        self.prev_cpu.len()
    }
}

/// Pure function that aggregates processes, optionally strips `.exe` suffixes, sorts by
/// `cfg.sort_by` descending, truncates to `cfg.count`, and sums memory across **all** processes.
pub fn build_proc_output(raw: &[RawProcSample], cfg: &ProcConfig) -> ProcScanOutput {
    let mut private_ws_sum: u64 = 0;
    let mut working_set_sum: u64 = 0;
    let mut private_commit_sum: u64 = 0;

    for p in raw {
        private_ws_sum = private_ws_sum.saturating_add(p.private_ws_bytes);
        working_set_sum = working_set_sum.saturating_add(p.working_set_bytes);
        private_commit_sum = private_commit_sum.saturating_add(p.private_commit_bytes);
    }

    let mut rows: Vec<ProcRow> = if cfg.aggregate_by_name {
        let mut by_key: HashMap<String, usize> = HashMap::new();
        let mut grouped: Vec<ProcRow> = Vec::new();

        for p in raw {
            let display_name = normalize_proc_name(&p.name, cfg.strip_exe_suffix);
            let group_key = display_name.to_lowercase();

            if let Some(&idx) = by_key.get(&group_key) {
                let row = &mut grouped[idx];
                row.instance_count = row.instance_count.saturating_add(1);
                row.private_ws_bytes = row.private_ws_bytes.saturating_add(p.private_ws_bytes);
                row.private_commit_bytes = row
                    .private_commit_bytes
                    .saturating_add(p.private_commit_bytes);
                row.cpu_pct = (row.cpu_pct + p.cpu_pct).clamp(0.0, 100.0);
                row.access_limited |= p.access_limited;
            } else {
                let idx = grouped.len();
                by_key.insert(group_key, idx);
                grouped.push(ProcRow {
                    name: display_name,
                    pid: None,
                    instance_count: 1,
                    private_ws_bytes: p.private_ws_bytes,
                    private_commit_bytes: p.private_commit_bytes,
                    cpu_pct: p.cpu_pct.clamp(0.0, 100.0),
                    access_limited: p.access_limited,
                });
            }
        }
        grouped
    } else {
        raw.iter()
            .map(|p| ProcRow {
                name: normalize_proc_name(&p.name, cfg.strip_exe_suffix),
                pid: Some(p.pid),
                instance_count: 1,
                private_ws_bytes: p.private_ws_bytes,
                private_commit_bytes: p.private_commit_bytes,
                cpu_pct: p.cpu_pct.clamp(0.0, 100.0),
                access_limited: p.access_limited,
            })
            .collect()
    };

    rows.sort_by(|a, b| match cfg.sort_by {
        ProcSortBy::PrivateWs => b
            .private_ws_bytes
            .cmp(&a.private_ws_bytes)
            .then_with(|| b.private_commit_bytes.cmp(&a.private_commit_bytes))
            .then_with(|| b.cpu_pct.total_cmp(&a.cpu_pct))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.pid.cmp(&b.pid)),
        ProcSortBy::Cpu => b
            .cpu_pct
            .total_cmp(&a.cpu_pct)
            .then_with(|| b.private_ws_bytes.cmp(&a.private_ws_bytes))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.pid.cmp(&b.pid)),
        ProcSortBy::PrivateCommit => b
            .private_commit_bytes
            .cmp(&a.private_commit_bytes)
            .then_with(|| b.private_ws_bytes.cmp(&a.private_ws_bytes))
            .then_with(|| b.cpu_pct.total_cmp(&a.cpu_pct))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.pid.cmp(&b.pid)),
    });

    rows.truncate(cfg.count);

    ProcScanOutput {
        top: rows,
        private_ws_sum,
        working_set_sum,
        private_commit_sum,
    }
}

/// Queries the live process table via `NtQuerySystemInformation(SystemProcessInformation)`
/// without requiring administrator privileges.
pub fn query_live_process_entries() -> Result<Vec<RawProcEntry>, ProcError> {
    let mut buf = Vec::new();
    query_system_processes(&mut buf)
}

fn normalize_proc_name(name: &str, strip_exe_suffix: bool) -> String {
    if strip_exe_suffix && name.len() > 4 {
        let tail = &name[name.len() - 4..];
        if tail.eq_ignore_ascii_case(".exe") {
            return name[..name.len() - 4].to_string();
        }
    }
    name.to_string()
}

fn ensure_buf_bytes(buf: &mut Vec<u64>, byte_len: usize) {
    let clamped = byte_len.min(MAX_BUF_BYTES);
    let words = clamped.div_ceil(size_of::<u64>());
    if buf.len() < words {
        buf.resize(words, 0);
    }
}

fn query_system_processes(buf: &mut Vec<u64>) -> Result<Vec<RawProcEntry>, ProcError> {
    if buf.is_empty() {
        ensure_buf_bytes(buf, INITIAL_BUF_BYTES);
    }

    let mut return_length: u32 = 0;

    for attempt in 0..=MAX_GROW_RETRIES {
        let byte_len = buf.len() * size_of::<u64>();
        let byte_len_u32 = u32::try_from(byte_len).unwrap_or(u32::MAX);
        return_length = 0;

        // SAFETY: `buf` is an 8-byte-aligned mutable buffer of `byte_len_u32` bytes, and
        // `return_length` is a valid out-pointer for `NtQuerySystemInformation`.
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessInformation,
                buf.as_mut_ptr().cast(),
                byte_len_u32,
                &mut return_length,
            )
        };

        if status == STATUS_INFO_LENGTH_MISMATCH {
            if attempt == MAX_GROW_RETRIES {
                return Err(ProcError::BufferExhausted {
                    retries: MAX_GROW_RETRIES,
                    return_length,
                });
            }
            let suggested = (return_length as usize).saturating_add(GROW_HEADROOM_BYTES);
            let next_bytes = suggested.max(byte_len.saturating_mul(2));
            if next_bytes > MAX_BUF_BYTES && byte_len >= MAX_BUF_BYTES {
                return Err(ProcError::BufferExhausted {
                    retries: attempt + 1,
                    return_length,
                });
            }
            ensure_buf_bytes(buf, next_bytes);
            continue;
        }

        if status.is_err() {
            return Err(ProcError::NtQuery {
                status: status.0 as u32,
            });
        }

        let valid_bytes = if return_length > 0 {
            (return_length as usize).min(byte_len)
        } else {
            byte_len
        };
        return Ok(parse_process_buffer(buf, valid_bytes));
    }

    Err(ProcError::BufferExhausted {
        retries: MAX_GROW_RETRIES,
        return_length,
    })
}

fn parse_process_buffer(buf: &[u64], valid_bytes: usize) -> Vec<RawProcEntry> {
    let total_bytes = valid_bytes.min(std::mem::size_of_val(buf));
    let base_ptr = buf.as_ptr().cast::<u8>();
    let base_addr = base_ptr as usize;
    let end_addr = base_addr.saturating_add(total_bytes);

    let mut entries = Vec::new();
    let mut offset: usize = 0;

    while let Some(entry_end) = offset.checked_add(size_of::<SystemProcessInformationNative>()) {
        if entry_end > total_bytes {
            break;
        }

        // SAFETY: Bounds check above guarantees `offset + size_of::<SystemProcessInformationNative>() <= total_bytes`.
        // `read_unaligned` avoids any alignment UB even if a malformed `next_entry_offset` is encountered.
        let info: SystemProcessInformationNative = unsafe {
            ptr::read_unaligned(
                base_ptr
                    .add(offset)
                    .cast::<SystemProcessInformationNative>(),
            )
        };

        let pid = info.unique_process_id as u32;
        if pid != 0 {
            let mut name = decode_unicode_string_in_bounds(info.image_name, base_addr, end_addr);
            if name.is_empty() {
                if pid == 4 {
                    name = "System".to_string();
                } else {
                    name = format!("PID {pid}");
                }
            }

            let kernel_100ns = info.kernel_time.max(0) as u64;
            let user_100ns = info.user_time.max(0) as u64;
            let cpu_time_100ns = kernel_100ns.saturating_add(user_100ns);

            entries.push(RawProcEntry {
                pid,
                create_time: info.create_time,
                name,
                cpu_time_100ns,
                private_ws_bytes: info.working_set_private_size.max(0) as u64,
                working_set_bytes: info.working_set_size as u64,
                private_commit_bytes: info.private_page_count as u64,
                access_limited: false,
            });
        }

        if info.next_entry_offset == 0 {
            break;
        }
        let Some(next_offset) = offset.checked_add(info.next_entry_offset as usize) else {
            break;
        };
        if next_offset <= offset || next_offset >= total_bytes {
            break;
        }
        offset = next_offset;
    }

    entries
}

fn decode_unicode_string_in_bounds(
    us: UNICODE_STRING,
    buf_start_addr: usize,
    buf_end_addr: usize,
) -> String {
    let byte_len = us.Length as usize;
    if byte_len == 0 || !byte_len.is_multiple_of(2) || us.Buffer.0.is_null() {
        return String::new();
    }

    let ptr_addr = us.Buffer.0 as usize;
    let Some(str_end_addr) = ptr_addr.checked_add(byte_len) else {
        return String::new();
    };
    // Ensure the UNICODE_STRING buffer lies strictly within the NtQuerySystemInformation buffer.
    if ptr_addr < buf_start_addr || str_end_addr > buf_end_addr {
        return String::new();
    }

    let char_len = byte_len / 2;
    let mut wide = Vec::with_capacity(char_len);
    for i in 0..char_len {
        // SAFETY: `ptr_addr + byte_len <= buf_end_addr` was verified above, so every 2-byte
        // UTF-16 code unit lies within the valid buffer slice.
        let code_unit = unsafe { ptr::read_unaligned((ptr_addr as *const u16).add(i)) };
        wide.push(code_unit);
    }
    String::from_utf16_lossy(&wide)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId};

    #[test]
    fn live_probe_verifies_struct_layout_and_units_against_win32() {
        let entries =
            query_live_process_entries().expect("NtQuerySystemInformation should succeed");
        assert!(!entries.is_empty(), "process list should not be empty");

        let my_pid = unsafe { GetCurrentProcessId() };
        let me = entries
            .iter()
            .find(|e| e.pid == my_pid)
            .expect("current test process must appear in NtQuerySystemInformation");

        assert!(
            me.private_ws_bytes > 0,
            "WorkingSetPrivateSize should be > 0, got {}",
            me.private_ws_bytes
        );
        assert!(
            me.working_set_bytes >= me.private_ws_bytes,
            "WorkingSetSize ({}) should be >= WorkingSetPrivateSize ({})",
            me.working_set_bytes,
            me.private_ws_bytes
        );
        assert!(
            me.private_commit_bytes > 0,
            "PrivatePageCount (private commit bytes) should be > 0"
        );
        assert!(
            me.create_time > 0,
            "CreateTime should be positive FILETIME ticks, got {}",
            me.create_time
        );

        // Cross-check against GetProcessMemoryInfo(PROCESS_MEMORY_COUNTERS_EX) to verify units (bytes).
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
                pmc.cb,
            )
        };
        assert!(ok.is_ok(), "GetProcessMemoryInfo failed: {ok:?}");

        // Allow modest drift between the two consecutive calls, but confirm same order of magnitude (bytes, not pages).
        let ws_ratio = (me.working_set_bytes as f64) / (pmc.WorkingSetSize.max(1) as f64);
        assert!(
            (0.25..=4.0).contains(&ws_ratio),
            "WorkingSetSize mismatch: nt={} vs win32={}",
            me.working_set_bytes,
            pmc.WorkingSetSize
        );
        let commit_ratio = (me.private_commit_bytes as f64) / (pmc.PrivateUsage.max(1) as f64);
        assert!(
            (0.25..=4.0).contains(&commit_ratio),
            "PrivatePageCount vs PrivateUsage mismatch (unit check): nt={} vs win32={}",
            me.private_commit_bytes,
            pmc.PrivateUsage
        );
    }
}
