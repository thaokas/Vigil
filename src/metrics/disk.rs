use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};

use crate::metrics::pdh::{CounterHandle, PdhQuery};
use crate::metrics::{DiskMetrics, DiskVolumeMetrics};

/// Win32 `DRIVE_FIXED` constant returned by `GetDriveTypeW`.
const DRIVE_FIXED_TYPE: u32 = 3;

const PATH_DISK_BUSY_PCT: &str = r"\PhysicalDisk(_Total)\% Disk Time";
const PATH_DISK_READ_BPS: &str = r"\PhysicalDisk(_Total)\Disk Read Bytes/sec";
const PATH_DISK_WRITE_BPS: &str = r"\PhysicalDisk(_Total)\Disk Write Bytes/sec";
const PATH_DISK_QUEUE_LEN: &str = r"\PhysicalDisk(_Total)\Current Disk Queue Length";

/// Physical disk activity collector backed by shared PDH `_Total` counters.
#[derive(Debug)]
pub struct DiskCollector {
    busy_pct: Option<CounterHandle>,
    read_bps: Option<CounterHandle>,
    write_bps: Option<CounterHandle>,
    queue_len: Option<CounterHandle>,
}

impl DiskCollector {
    /// Registers physical disk counters on the shared [`PdhQuery`]:
    /// - `\PhysicalDisk(_Total)\% Disk Time`
    /// - `\PhysicalDisk(_Total)\Disk Read Bytes/sec`
    /// - `\PhysicalDisk(_Total)\Disk Write Bytes/sec`
    /// - `\PhysicalDisk(_Total)\Current Disk Queue Length`
    ///
    /// Missing individual counters degrade gracefully to `0.0` without panicking.
    pub fn new(pdh: &mut PdhQuery) -> Self {
        Self {
            busy_pct: register_optional(pdh, PATH_DISK_BUSY_PCT),
            read_bps: register_optional(pdh, PATH_DISK_READ_BPS),
            write_bps: register_optional(pdh, PATH_DISK_WRITE_BPS),
            queue_len: register_optional(pdh, PATH_DISK_QUEUE_LEN),
        }
    }

    /// Reads the latest formatted physical disk counters from `pdh`.
    ///
    /// Assumes the caller has already called `pdh.collect()`. `busy_pct` is clamped to
    /// `0.0..=100.0` because Windows `% Disk Time` can transiently exceed 100% under deep queues
    /// or multi-disk parallelism.
    pub fn sample(&self, pdh: &PdhQuery) -> DiskMetrics {
        build_disk_metrics(
            read_optional(pdh, self.busy_pct, PATH_DISK_BUSY_PCT),
            read_optional(pdh, self.read_bps, PATH_DISK_READ_BPS),
            read_optional(pdh, self.write_bps, PATH_DISK_WRITE_BPS),
            read_optional(pdh, self.queue_len, PATH_DISK_QUEUE_LEN),
        )
    }
}

/// Clamps raw Windows `% Disk Time` to `0.0..=100.0`, mapping non-finite values to `0.0`.
#[inline]
pub fn clamp_disk_busy_pct(raw: f64) -> f32 {
    if raw.is_finite() {
        raw.clamp(0.0, 100.0) as f32
    } else {
        0.0
    }
}

/// Pure constructor that sanitizes and clamps raw PDH readings into [`DiskMetrics`].
pub fn build_disk_metrics(
    busy_pct: Option<f64>,
    read_bps: Option<f64>,
    write_bps: Option<f64>,
    queue_len: Option<f64>,
) -> DiskMetrics {
    DiskMetrics {
        busy_pct: busy_pct.map_or(0.0, clamp_disk_busy_pct),
        read_bps: sanitize_non_negative_f64(read_bps),
        write_bps: sanitize_non_negative_f64(write_bps),
        queue_len: sanitize_non_negative_f64(queue_len) as f32,
        volumes: Vec::new(),
    }
}

/// Enumerates local fixed drive letters (`C:`, `D:`, ...) and queries their capacity/free space.
///
/// Only `DRIVE_FIXED` volumes are queried so optical/network/removable drives never stall the
/// sampling thread.
pub fn query_fixed_volumes() -> Vec<DiskVolumeMetrics> {
    // SAFETY: `GetLogicalDrives` has no preconditions and returns a bitmask of drive letters A..Z.
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return Vec::new();
    }

    let mut volumes = Vec::new();
    for idx in 0..26u32 {
        if (mask & (1u32 << idx)) == 0 {
            continue;
        }
        let letter = (b'A' + idx as u8) as char;
        let root_w: [u16; 4] = [letter as u16, b':' as u16, b'\\' as u16, 0];

        // SAFETY: `root_w` is NUL-terminated UTF-16 (`"X:\\\0"`).
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) };
        if drive_type != DRIVE_FIXED_TYPE {
            continue;
        }

        let mut free_avail: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free: u64 = 0;
        // SAFETY: Valid NUL-terminated path and out-pointers.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(root_w.as_ptr()),
                Some(&mut free_avail),
                Some(&mut total_bytes),
                Some(&mut total_free),
            )
        };
        if ok.is_ok() && total_bytes > 0 {
            let free_bytes = free_avail.min(total_bytes);
            let used_bytes = total_bytes.saturating_sub(free_bytes);
            volumes.push(DiskVolumeMetrics {
                mount: format!("{letter}:"),
                used_bytes,
                total_bytes,
                free_bytes,
            });
        }
    }
    volumes
}

#[inline]
fn sanitize_non_negative_f64(raw: Option<f64>) -> f64 {
    match raw {
        Some(v) if v.is_finite() => v.max(0.0),
        _ => 0.0,
    }
}

fn register_optional(pdh: &mut PdhQuery, path: &str) -> Option<CounterHandle> {
    match pdh.add_english_counter(path) {
        Ok(handle) => Some(handle),
        Err(err) => {
            log::warn!("PDH disk counter '{path}' unavailable: {err}");
            None
        }
    }
}

fn read_optional(pdh: &PdhQuery, handle: Option<CounterHandle>, path: &str) -> Option<f64> {
    let h = handle?;
    match pdh.get_f64(h) {
        Ok(val) => val,
        Err(err) => {
            log::debug!("PDH disk counter '{path}' read failed: {err}");
            None
        }
    }
}
