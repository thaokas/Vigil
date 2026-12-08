use std::mem::size_of;

use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use crate::platform::MonitorRect;

const DEFAULT_DPI: u32 = 96;

/// Enumerates all active display monitors with full bounds, work area, DPI, and device names.
///
/// Coordinates are signed (`i32`) to preserve negative virtual desktop origins on multi-monitor
/// setups (e.g., a secondary portrait display positioned to the left/above the primary monitor).
pub fn enumerate_monitors() -> Vec<MonitorRect> {
    let mut monitors = Vec::new();
    let data = LPARAM((&mut monitors as *mut Vec<MonitorRect>) as isize);

    // SAFETY: `enum_monitor_proc` only reads the valid pointer passed in `data` for the
    // synchronous duration of `EnumDisplayMonitors`, and does not unwind across FFI.
    let ok = unsafe { EnumDisplayMonitors(None, None, Some(enum_monitor_proc), data) };
    if !ok.as_bool() {
        log::warn!("EnumDisplayMonitors returned FALSE; monitor list may be incomplete");
    }

    monitors
}

/// Strictly looks up a monitor by `device_name` without falling back to the primary display.
///
/// - When `device_name` is empty (or whitespace), returns the primary monitor.
/// - Otherwise matches `"DISPLAY2"` or `"\\\\.\\DISPLAY2"` case-insensitively.
/// - Returns `None` if the requested monitor is currently disconnected (useful for hotplug recovery).
pub fn find_monitor_strict(device_name: &str) -> Option<MonitorRect> {
    let monitors = enumerate_monitors();
    select_monitor_strict(&monitors, device_name).cloned()
}

/// Looks up the target monitor by `device_name`, falling back to the primary monitor with a
/// warning if the requested display is not found.
///
/// - When `device_name` is empty (or whitespace), returns the primary monitor.
/// - Supports both shorthand (`"DISPLAY2"`) and full Win32 device paths (`"\\\\.\\DISPLAY2"`),
///   matched case-insensitively.
pub fn find_target_monitor(device_name: &str) -> Option<MonitorRect> {
    let monitors = enumerate_monitors();
    select_monitor_with_fallback(&monitors, device_name).cloned()
}

/// Finds a currently connected monitor by its raw `HMONITOR` handle value.
pub fn find_monitor_by_hmonitor(hmonitor: isize) -> Option<MonitorRect> {
    if hmonitor == 0 {
        return None;
    }
    enumerate_monitors()
        .into_iter()
        .find(|m| m.hmonitor == hmonitor)
}

/// Strips optional whitespace and leading `\\.\` device prefix for display name comparison.
pub fn normalize_device_name(name: &str) -> &str {
    let trimmed = name.trim();
    trimmed.strip_prefix(r"\\.\").unwrap_or(trimmed)
}

/// Checks whether a monitor's Win32 device name matches `query` (supporting both `"DISPLAY2"`
/// and `"\\\\.\\DISPLAY2"`, case-insensitively).
pub fn device_name_matches(monitor_device: &str, query: &str) -> bool {
    let q = normalize_device_name(query);
    if q.is_empty() {
        return false;
    }
    normalize_device_name(monitor_device).eq_ignore_ascii_case(q)
}

/// Pure strict selection helper over a slice of monitors (no fallback when `device_name` is
/// non-empty and missing).
pub fn select_monitor_strict<'a>(
    monitors: &'a [MonitorRect],
    device_name: &str,
) -> Option<&'a MonitorRect> {
    let trimmed = device_name.trim();
    if trimmed.is_empty() {
        return primary_monitor(monitors);
    }
    monitors
        .iter()
        .find(|m| device_name_matches(&m.device_name, trimmed))
}

/// Pure selection helper with primary-display fallback and warning when `device_name` is missing.
pub fn select_monitor_with_fallback<'a>(
    monitors: &'a [MonitorRect],
    device_name: &str,
) -> Option<&'a MonitorRect> {
    let trimmed = device_name.trim();
    if trimmed.is_empty() {
        return primary_monitor(monitors);
    }

    if let Some(found) = monitors
        .iter()
        .find(|m| device_name_matches(&m.device_name, trimmed))
    {
        return Some(found);
    }

    let available: Vec<&str> = monitors.iter().map(|m| m.device_name.as_str()).collect();
    log::warn!(
        "Target monitor '{}' not found (available: {:?}); falling back to primary monitor",
        device_name,
        available
    );
    primary_monitor(monitors)
}

fn primary_monitor(monitors: &[MonitorRect]) -> Option<&MonitorRect> {
    monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
}

fn utf16_null_terminated_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

unsafe extern "system" fn enum_monitor_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _clip_rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    if data.0 == 0 {
        return TRUE;
    }

    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;

    // SAFETY: `info` is a properly initialized `MONITORINFOEXW` whose first field is `MONITORINFO`
    // with `cbSize = size_of::<MONITORINFOEXW>()`.
    let got_info = unsafe {
        GetMonitorInfoW(
            hmonitor,
            (&mut info as *mut MONITORINFOEXW).cast::<MONITORINFO>(),
        )
    };
    if !got_info.as_bool() {
        return TRUE;
    }

    let mut dpi_x = DEFAULT_DPI;
    let mut dpi_y = DEFAULT_DPI;
    // SAFETY: Valid mutable pointers passed to `GetDpiForMonitor`.
    let dpi = match unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
    {
        Ok(()) if dpi_x > 0 => dpi_x,
        _ => DEFAULT_DPI,
    };

    let rc = info.monitorInfo.rcMonitor;
    let work = info.monitorInfo.rcWork;
    let device_name = utf16_null_terminated_to_string(&info.szDevice);
    let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

    let monitor = MonitorRect {
        hmonitor: hmonitor.0 as isize,
        device_name,
        x: rc.left,
        y: rc.top,
        width: rc.right - rc.left,
        height: rc.bottom - rc.top,
        work_x: work.left,
        work_y: work.top,
        work_width: work.right - work.left,
        work_height: work.bottom - work.top,
        dpi,
        is_primary,
    };

    // SAFETY: `data.0` was created from `&mut Vec<MonitorRect>` in `enumerate_monitors`.
    let monitors = unsafe { &mut *(data.0 as *mut Vec<MonitorRect>) };
    monitors.push(monitor);

    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_monitors() -> Vec<MonitorRect> {
        vec![
            MonitorRect {
                hmonitor: 1,
                device_name: r"\\.\DISPLAY1".to_string(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                work_x: 0,
                work_y: 0,
                work_width: 2560,
                work_height: 1392,
                dpi: 120,
                is_primary: true,
            },
            MonitorRect {
                hmonitor: 2,
                device_name: r"\\.\DISPLAY2".to_string(),
                x: -1440,
                y: -572,
                width: 1440,
                height: 2560,
                work_x: -1440,
                work_y: -572,
                work_width: 1440,
                work_height: 2512,
                dpi: 96,
                is_primary: false,
            },
        ]
    }

    #[test]
    fn device_name_matching_handles_shorthand_full_and_case() {
        assert!(device_name_matches(r"\\.\DISPLAY2", "DISPLAY2"));
        assert!(device_name_matches(r"\\.\DISPLAY2", "display2"));
        assert!(device_name_matches(r"\\.\DISPLAY2", r"\\.\DISPLAY2"));
        assert!(device_name_matches(r"\\.\DISPLAY2", r"\\.\display2"));
        assert!(device_name_matches(r"\\.\DISPLAY2", "  Display2  "));
        assert!(!device_name_matches(r"\\.\DISPLAY2", "DISPLAY1"));
        assert!(!device_name_matches(r"\\.\DISPLAY2", "DISPLAY20"));
        assert!(!device_name_matches(r"\\.\DISPLAY2", ""));
    }

    #[test]
    fn select_preserves_negative_coordinates() {
        let monitors = sample_monitors();
        let target = select_monitor_strict(&monitors, "display2").expect("DISPLAY2 should match");
        assert_eq!(target.x, -1440);
        assert_eq!(target.y, -572);
        assert_eq!(target.width, 1440);
        assert_eq!(target.height, 2560);
        assert_eq!(target.work_x, -1440);
        assert_eq!(target.work_y, -572);
        assert_eq!(target.work_height, 2512);
        assert_eq!(target.dpi, 96);
        assert!(!target.is_primary);
    }

    #[test]
    fn empty_name_returns_primary_monitor() {
        let monitors = sample_monitors();
        let primary = select_monitor_with_fallback(&monitors, "").expect("primary monitor");
        assert_eq!(primary.device_name, r"\\.\DISPLAY1");
        assert!(primary.is_primary);

        let strict_primary = select_monitor_strict(&monitors, "   ").expect("strict primary");
        assert_eq!(strict_primary.device_name, r"\\.\DISPLAY1");
    }

    #[test]
    fn missing_monitor_falls_back_only_in_non_strict_lookup() {
        let monitors = sample_monitors();
        assert!(select_monitor_strict(&monitors, "DISPLAY9").is_none());

        let fallback =
            select_monitor_with_fallback(&monitors, "DISPLAY9").expect("fallback to primary");
        assert_eq!(fallback.device_name, r"\\.\DISPLAY1");
        assert!(fallback.is_primary);

        assert!(select_monitor_with_fallback(&[], "DISPLAY2").is_none());
        assert!(select_monitor_strict(&[], "DISPLAY2").is_none());
    }

    #[test]
    fn enumerate_live_monitors_returns_at_least_primary() {
        let monitors = enumerate_monitors();
        assert!(
            !monitors.is_empty(),
            "expected at least one display monitor"
        );
        let primary = find_target_monitor("").expect("expected primary monitor");
        assert!(primary.width > 0 && primary.height > 0);
        assert!(primary.dpi >= 96);
    }
}
