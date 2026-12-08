use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowRect, IsIconic,
    IsWindowVisible,
};

use crate::platform::{MonitorRect, RectI};

/// Edge tolerance (in physical pixels) when checking whether a window rectangle
/// fully covers the target monitor.
pub const FULLSCREEN_TOLERANCE_PX: i32 = 2;

/// Desktop / shell host window classes that occupy the full display or taskbar
/// and must never be mistaken for a fullscreen application.
const IGNORED_SHELL_CLASSES: [&str; 4] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];

/// Returns `true` if and only if the current foreground window is a fullscreen
/// (or borderless-fullscreen) application located on `target` (the monitor
/// hosting the status strip).
///
/// Crucially, when the user runs a fullscreen game on the primary monitor while
/// the status strip sits on a secondary display (`DISPLAY2`), `MonitorFromWindow`
/// returns a different `HMONITOR` than `target.hmonitor` and this function
/// immediately returns `false`.
pub fn is_target_monitor_fullscreen(target: &MonitorRect, self_hwnd: isize) -> bool {
    if target.hmonitor == 0 || target.width <= 0 || target.height <= 0 {
        return false;
    }

    // SAFETY: `GetForegroundWindow` has no preconditions and may return a null HWND.
    let fg = unsafe { GetForegroundWindow() };
    let fg_raw = fg.0 as isize;
    if fg_raw == 0 || fg_raw == self_hwnd {
        return false;
    }

    // SAFETY: `GetDesktopWindow` / `GetShellWindow` are safe handle queries.
    unsafe {
        if fg == GetDesktopWindow() || fg == GetShellWindow() {
            return false;
        }
    }

    // SAFETY: `fg` is a non-null HWND returned by `GetForegroundWindow`.
    let is_visible = unsafe { IsWindowVisible(fg).as_bool() };
    if !is_visible {
        return false;
    }

    // SAFETY: `fg` is a valid non-null HWND.
    let is_minimized = unsafe { IsIconic(fg).as_bool() };
    if is_minimized {
        return false;
    }

    let class_name = window_class_name(fg);
    if is_ignored_shell_class(&class_name) {
        return false;
    }

    // Per-monitor filter: immediately return `false` if the foreground window is on
    // a different monitor (e.g., primary display fullscreen while strip is on DISPLAY2).
    // SAFETY: `fg` is a valid non-null HWND; `MONITOR_DEFAULTTONULL` returns null if unmapped.
    let fg_monitor = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONULL) };
    let fg_hmonitor = fg_monitor.0 as isize;
    if fg_hmonitor == 0 || fg_hmonitor != target.hmonitor {
        return false;
    }

    let Some(win_rect) = effective_window_rect(fg) else {
        return false;
    };

    evaluate_fullscreen_candidate(
        fg_raw,
        self_hwnd,
        is_visible,
        is_minimized,
        &class_name,
        fg_hmonitor,
        win_rect,
        target,
    )
}

/// Pure decision function for fullscreen evaluation, factored out for deterministic
/// unit testing across multi-monitor, shell-class, visibility, and geometry cases.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_fullscreen_candidate(
    fg_hwnd: isize,
    self_hwnd: isize,
    is_visible: bool,
    is_minimized: bool,
    class_name: &str,
    fg_hmonitor: isize,
    win_rect: RectI,
    target: &MonitorRect,
) -> bool {
    if fg_hwnd == 0 || fg_hwnd == self_hwnd || !is_visible || is_minimized {
        return false;
    }
    if target.hmonitor == 0 || fg_hmonitor == 0 || fg_hmonitor != target.hmonitor {
        return false;
    }
    if is_ignored_shell_class(class_name) {
        return false;
    }
    rect_covers_monitor(win_rect, target.rect())
}

/// Returns `true` if `class_name` is a known Windows desktop/taskbar host class
/// that must never trigger fullscreen auto-hide.
pub fn is_ignored_shell_class(class_name: &str) -> bool {
    let trimmed = class_name.trim();
    IGNORED_SHELL_CLASSES
        .iter()
        .any(|ignored| trimmed.eq_ignore_ascii_case(ignored))
}

/// Pure geometry check: returns `true` when `win` completely covers `mon`
/// within [`FULLSCREEN_TOLERANCE_PX`] (±2 px) on each edge.
///
/// Supports negative virtual-desktop coordinates (e.g., secondary monitors placed
/// to the left of or above the primary monitor).
pub fn rect_covers_monitor(win: RectI, mon: RectI) -> bool {
    if win.width <= 0 || win.height <= 0 || mon.width <= 0 || mon.height <= 0 {
        return false;
    }

    let tol = FULLSCREEN_TOLERANCE_PX;
    win.left() <= mon.left().saturating_add(tol)
        && win.top() <= mon.top().saturating_add(tol)
        && win.right() >= mon.right().saturating_sub(tol)
        && win.bottom() >= mon.bottom().saturating_sub(tol)
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is a valid writable UTF-16 slice passed to `GetClassNameW`.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len == 0 {
        return String::new();
    }
    let count = (len as usize).min(buf.len());
    String::from_utf16_lossy(&buf[..count])
}

/// Retrieves the window's effective bounding rectangle in physical screen coordinates.
///
/// Prefers `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` when it returns a
/// valid non-degenerate rectangle (excluding invisible Windows 10/11 resize margins),
/// falling back to `GetWindowRect` if DWM is unavailable or fails.
fn effective_window_rect(hwnd: HWND) -> Option<RectI> {
    let mut dwm_rc = RECT::default();
    // SAFETY: `dwm_rc` is a properly sized `RECT` buffer matching `DWMWA_EXTENDED_FRAME_BOUNDS`.
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut dwm_rc as *mut RECT).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
    }
    .is_ok();

    if dwm_ok && dwm_rc.right > dwm_rc.left && dwm_rc.bottom > dwm_rc.top {
        return Some(RectI::from_ltrb(
            dwm_rc.left,
            dwm_rc.top,
            dwm_rc.right,
            dwm_rc.bottom,
        ));
    }

    let mut rc = RECT::default();
    // SAFETY: `rc` is a valid mutable `RECT` pointer.
    unsafe { GetWindowRect(hwnd, &mut rc) }.ok()?;
    Some(RectI::from_ltrb(rc.left, rc.top, rc.right, rc.bottom))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secondary_portrait_monitor() -> MonitorRect {
        MonitorRect {
            hmonitor: 0x2002,
            device_name: r"\\.\DISPLAY2".to_string(),
            x: -1440,
            y: -572,
            width: 1440,
            height: 2560,
            work_x: -1440,
            work_y: -372,
            work_width: 1440,
            work_height: 2360,
            dpi: 96,
            is_primary: false,
        }
    }

    #[test]
    fn rect_covers_monitor_exact_and_oversized() {
        let mon = RectI::new(-1440, -572, 1440, 2560);
        assert!(rect_covers_monitor(mon, mon));
        assert!(rect_covers_monitor(
            RectI::new(-1448, -580, 1456, 2576),
            mon
        ));
    }

    #[test]
    fn rect_covers_monitor_respects_two_pixel_tolerance() {
        let mon = RectI::new(-1440, -572, 1440, 2560);

        // Inset by exactly 2 px on every side -> still considered fullscreen.
        let inset_2px = RectI::from_ltrb(
            mon.left() + 2,
            mon.top() + 2,
            mon.right() - 2,
            mon.bottom() - 2,
        );
        assert!(rect_covers_monitor(inset_2px, mon));

        // Inset by 3 px on any single edge -> must NOT be considered fullscreen.
        let gap_left = RectI::from_ltrb(mon.left() + 3, mon.top(), mon.right(), mon.bottom());
        let gap_top = RectI::from_ltrb(mon.left(), mon.top() + 3, mon.right(), mon.bottom());
        let gap_right = RectI::from_ltrb(mon.left(), mon.top(), mon.right() - 3, mon.bottom());
        let gap_bottom = RectI::from_ltrb(mon.left(), mon.top(), mon.right(), mon.bottom() - 3);
        assert!(!rect_covers_monitor(gap_left, mon));
        assert!(!rect_covers_monitor(gap_top, mon));
        assert!(!rect_covers_monitor(gap_right, mon));
        assert!(!rect_covers_monitor(gap_bottom, mon));
    }

    #[test]
    fn rect_covers_monitor_rejects_appbar_maximized_and_degenerate_rects() {
        let mon = RectI::new(-1440, -572, 1440, 2560);
        // Maximized window below 200 px AppBar starts at y = -372.
        let maximized_below_strip = RectI::new(-1440, -372, 1440, 2360);
        assert!(!rect_covers_monitor(maximized_below_strip, mon));

        // Degenerate rects must never match.
        assert!(!rect_covers_monitor(RectI::new(-1440, -572, 0, 2560), mon));
        assert!(!rect_covers_monitor(RectI::new(-1440, -572, 1440, 0), mon));
        assert!(!rect_covers_monitor(mon, RectI::new(0, 0, 0, 0)));
    }

    #[test]
    fn ignored_shell_classes_are_filtered_case_insensitively() {
        assert!(is_ignored_shell_class("Progman"));
        assert!(is_ignored_shell_class("progman"));
        assert!(is_ignored_shell_class("WorkerW"));
        assert!(is_ignored_shell_class("Shell_TrayWnd"));
        assert!(is_ignored_shell_class("Shell_SecondaryTrayWnd"));
        assert!(is_ignored_shell_class("  SHELL_SECONDARYTRAYWND "));

        assert!(!is_ignored_shell_class("Chrome_WidgetWin_1"));
        assert!(!is_ignored_shell_class("UnrealWindow"));
        assert!(!is_ignored_shell_class("mpv"));
        assert!(!is_ignored_shell_class(""));
    }

    #[test]
    fn primary_monitor_fullscreen_does_not_hide_secondary_strip() {
        let display2 = secondary_portrait_monitor();
        let primary_hmonitor: isize = 0x1001;
        let primary_game_rect = RectI::new(0, 0, 2560, 1440);

        // Fullscreen game on primary monitor (0x1001) while strip is on DISPLAY2 (0x2002).
        assert!(!evaluate_fullscreen_candidate(
            0x9001,
            0x5555,
            true,
            false,
            "UnrealWindow",
            primary_hmonitor,
            primary_game_rect,
            &display2,
        ));

        // Even if some malformed window reported DISPLAY2 coordinates, mismatched HMONITOR
        // still immediately returns false.
        assert!(!evaluate_fullscreen_candidate(
            0x9001,
            0x5555,
            true,
            false,
            "UnrealWindow",
            primary_hmonitor,
            display2.rect(),
            &display2,
        ));
    }

    #[test]
    fn target_monitor_fullscreen_triggers_only_for_valid_visible_non_shell_app() {
        let display2 = secondary_portrait_monitor();
        let full_rect = display2.rect();

        // Borderless fullscreen video player on DISPLAY2 -> true.
        assert!(evaluate_fullscreen_candidate(
            0x9002,
            0x5555,
            true,
            false,
            "Chrome_WidgetWin_1",
            display2.hmonitor,
            full_rect,
            &display2,
        ));

        // Desktop WorkerW covering DISPLAY2 -> false.
        assert!(!evaluate_fullscreen_candidate(
            0x9003,
            0x5555,
            true,
            false,
            "WorkerW",
            display2.hmonitor,
            full_rect,
            &display2,
        ));

        // Self strip window -> false.
        assert!(!evaluate_fullscreen_candidate(
            0x5555,
            0x5555,
            true,
            false,
            "VigilStrip",
            display2.hmonitor,
            full_rect,
            &display2,
        ));

        // Minimized or invisible window -> false.
        assert!(!evaluate_fullscreen_candidate(
            0x9004,
            0x5555,
            true,
            true,
            "mpv",
            display2.hmonitor,
            full_rect,
            &display2,
        ));
        assert!(!evaluate_fullscreen_candidate(
            0x9004,
            0x5555,
            false,
            false,
            "mpv",
            display2.hmonitor,
            full_rect,
            &display2,
        ));
    }
}
