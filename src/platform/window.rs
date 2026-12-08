use std::ffi::c_void;
use std::mem::size_of_val;

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMNCRP_ENABLED,
    DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, GetWindowRect, IsIconic, IsZoomed, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE,
    GWL_STYLE, HWND_NOTOPMOST, HWND_TOPMOST, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
    SW_SHOWNOACTIVATE, SW_SHOWNORMAL, WS_BORDER, WS_CAPTION, WS_CLIPCHILDREN, WS_DLGFRAME,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

use crate::config::Anchor;
use crate::platform::{MonitorRect, RectI};

/// Enables Per-Monitor DPI Awareness v2 for the current process.
///
/// Must be called as early as possible at process entry (before creating any window).
/// Silently logs if already set by an embedded application manifest or prior call.
pub fn enable_per_monitor_dpi_v2() {
    // SAFETY: `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` is a valid predefined Win32 handle.
    if let Err(err) =
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
    {
        log::debug!("SetProcessDpiAwarenessContext(PMv2) returned: {err}");
    }
}

/// Applies the base borderless status-strip window styles to an existing HWND
/// (compatible with both raw `CreateWindowExW` and `eframe`/`winit` windows):
///
/// - Forces borderless `WS_POPUP` (strips caption, border, thick frame, sysmenu, min/max boxes).
/// - Adds `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` and strips `WS_EX_APPWINDOW` so the strip never
///   appears in the taskbar or `Alt+Tab` and never steals foreground focus when clicked.
/// - Disables DWM non-client rendering / drop shadow (`DWMNCRP_DISABLED`) and Win11 rounded
///   corners (`DWMWCP_DONOTROUND`) for a crisp opaque rectangle.
pub fn apply_strip_base_styles(hwnd: isize) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };

    // 1. Borderless WS_POPUP style.
    // SAFETY: Valid HWND passed to `GetWindowLongPtrW` / `SetWindowLongPtrW`.
    unsafe {
        let cur_style = GetWindowLongPtrW(handle, GWL_STYLE);
        let strip_mask = (WS_CAPTION.0
            | WS_THICKFRAME.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0
            | WS_SYSMENU.0
            | WS_BORDER.0
            | WS_DLGFRAME.0) as isize;
        let new_style = (cur_style & !strip_mask) | (WS_POPUP.0 as isize);
        SetWindowLongPtrW(handle, GWL_STYLE, new_style);

        // 2. Extended styles: hidden from taskbar & Alt+Tab, never activates on click.
        let cur_ex = GetWindowLongPtrW(handle, GWL_EXSTYLE);
        let new_ex = (cur_ex & !(WS_EX_APPWINDOW.0 as isize))
            | (WS_EX_TOOLWINDOW.0 as isize)
            | (WS_EX_NOACTIVATE.0 as isize);
        SetWindowLongPtrW(handle, GWL_EXSTYLE, new_ex);
    }

    // 3. Disable DWM non-client shadow and Win11 rounded corners (best-effort).
    let nc_policy = DWMNCRP_DISABLED;
    // SAFETY: Pointer and byte size match `DWMNCRENDERINGPOLICY`.
    let _ = unsafe {
        DwmSetWindowAttribute(
            handle,
            DWMWA_NCRENDERING_POLICY,
            (&nc_policy as *const _) as *const c_void,
            size_of_val(&nc_policy) as u32,
        )
    };

    let corner_pref = DWMWCP_DONOTROUND;
    // SAFETY: Pointer and byte size match `DWM_WINDOW_CORNER_PREFERENCE`.
    let _ = unsafe {
        DwmSetWindowAttribute(
            handle,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const _) as *const c_void,
            size_of_val(&corner_pref) as u32,
        )
    };

    let zero_margins = MARGINS::default();
    // SAFETY: Valid HWND and MARGINS struct.
    let _ = unsafe { DwmExtendFrameIntoClientArea(handle, &zero_margins) };

    // 4. Flush frame/style changes without moving, resizing, or activating.
    // SAFETY: Valid HWND passed to `SetWindowPos`.
    let _ = unsafe {
        SetWindowPos(
            handle,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
    };
}

/// Applies custom-chrome resizable application window styles to `hwnd`:
///
/// - Standard overlapped resizable frame (`WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU`)
///   paired with `WM_NCCALCSIZE` returning 0 so VIGIL draws its own Pi-style title bar while
///   keeping native Aero Snap, smooth edge resize, maximize animations, and Win11 drop shadow.
/// - Appears in Taskbar & `Alt+Tab` (`WS_EX_APPWINDOW`), strips `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`.
/// - Enables Win11 rounded corners (`DWMWCP_ROUND`) and 1 px DWM shadow frame.
pub fn apply_windowed_styles(hwnd: isize) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };

    // SAFETY: Valid HWND passed to Win32 style APIs.
    unsafe {
        let cur_style = GetWindowLongPtrW(handle, GWL_STYLE);
        let win_bits = (WS_OVERLAPPED.0
            | WS_CAPTION.0
            | WS_THICKFRAME.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0
            | WS_SYSMENU.0
            | WS_CLIPCHILDREN.0) as isize;
        let new_style = (cur_style & !(WS_POPUP.0 as isize)) | win_bits;
        SetWindowLongPtrW(handle, GWL_STYLE, new_style);

        let cur_ex = GetWindowLongPtrW(handle, GWL_EXSTYLE);
        let strip_ex =
            (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0)
                as isize;
        let new_ex = (cur_ex & !strip_ex) | (WS_EX_APPWINDOW.0 as isize);
        SetWindowLongPtrW(handle, GWL_EXSTYLE, new_ex);
    }

    let nc_policy = DWMNCRP_ENABLED;
    // SAFETY: Pointer and byte size match `DWMNCRENDERINGPOLICY`.
    let _ = unsafe {
        DwmSetWindowAttribute(
            handle,
            DWMWA_NCRENDERING_POLICY,
            (&nc_policy as *const _) as *const c_void,
            size_of_val(&nc_policy) as u32,
        )
    };

    let corner_pref = DWMWCP_ROUND;
    // SAFETY: Pointer and byte size match `DWM_WINDOW_CORNER_PREFERENCE`.
    let _ = unsafe {
        DwmSetWindowAttribute(
            handle,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const _) as *const c_void,
            size_of_val(&corner_pref) as u32,
        )
    };

    // Extend 1 px top glass margin so DWM renders a crisp native drop shadow around the borderless window.
    let shadow_margins = MARGINS {
        cxLeftWidth: 0,
        cxRightWidth: 0,
        cyTopHeight: 1,
        cyBottomHeight: 0,
    };
    // SAFETY: Valid HWND and MARGINS struct.
    let _ = unsafe { DwmExtendFrameIntoClientArea(handle, &shadow_margins) };

    // SAFETY: Valid HWND passed to `SetWindowPos`.
    let _ = unsafe {
        SetWindowPos(
            handle,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
    };
}

/// Shows and activates `hwnd` as a normal desktop application window.
pub fn show_window_normal(hwnd: isize) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };
    // SAFETY: Valid HWND.
    unsafe {
        if IsIconic(handle).as_bool() {
            let _ = ShowWindow(handle, SW_RESTORE);
        } else {
            let _ = ShowWindow(handle, SW_SHOWNORMAL);
        }
        let _ = SetForegroundWindow(handle);
    }
}

/// Minimizes `hwnd`.
pub fn minimize_window(hwnd: isize) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };
    // SAFETY: Valid HWND.
    unsafe {
        let _ = ShowWindow(handle, SW_MINIMIZE);
    }
}

/// Toggles between maximized and restored states for `hwnd`.
pub fn toggle_maximize_window(hwnd: isize) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };
    // SAFETY: Valid HWND.
    unsafe {
        if IsZoomed(handle).as_bool() {
            let _ = ShowWindow(handle, SW_RESTORE);
        } else {
            let _ = ShowWindow(handle, SW_MAXIMIZE);
        }
    }
}

/// Returns `true` when `hwnd` is currently maximized.
pub fn is_window_maximized(hwnd: isize) -> bool {
    let Some(handle) = to_hwnd(hwnd) else {
        return false;
    };
    // SAFETY: Valid HWND.
    unsafe { IsZoomed(handle).as_bool() }
}

/// Returns `true` when `hwnd` is currently minimized.
pub fn is_window_minimized(hwnd: isize) -> bool {
    let Some(handle) = to_hwnd(hwnd) else {
        return false;
    };
    // SAFETY: Valid HWND.
    unsafe { IsIconic(handle).as_bool() }
}

/// Queries the current outer screen rectangle of `hwnd`.
pub fn get_window_rect(hwnd: isize) -> Option<RectI> {
    let handle = to_hwnd(hwnd)?;
    let mut rc = RECT::default();
    // SAFETY: Valid HWND and RECT out-pointer.
    unsafe { GetWindowRect(handle, &mut rc) }.ok()?;
    Some(RectI::from_ltrb(rc.left, rc.top, rc.right, rc.bottom))
}

/// Computes the initial physical window rectangle on `monitor` from logical DIP dimensions and
/// optional saved screen coordinates, centering in `monitor.work_rect()` when no saved position is set.
pub fn compute_windowed_rect(
    monitor: &MonitorRect,
    width_dip: u32,
    height_dip: u32,
    saved_x: Option<i32>,
    saved_y: Option<i32>,
) -> RectI {
    let dpi = if monitor.dpi > 0 { monitor.dpi } else { 96 };
    let scale = (dpi as f32 / 96.0).max(0.5);
    let work = monitor.work_rect();
    let max_w = work.width.max(460);
    let max_h = work.height.max(220);

    let phys_w = ((width_dip as f32) * scale).round() as i32;
    let phys_h = ((height_dip as f32) * scale).round() as i32;
    let w = phys_w.clamp(460.min(max_w), max_w);
    let h = phys_h.clamp(220.min(max_h), max_h);

    let (x, y) = match (saved_x, saved_y) {
        (Some(sx), Some(sy)) => {
            // Keep at least part of the titlebar visible on the target monitor if off-screen.
            let min_x = work.left() - w + 120;
            let max_x = work.right() - 120;
            let min_y = work.top();
            let max_y = (work.bottom() - 60).max(work.top());
            (sx.clamp(min_x, max_x), sy.clamp(min_y, max_y))
        }
        _ => (
            work.left() + (work.width - w) / 2,
            work.top() + (work.height - h) / 2,
        ),
    };
    RectI::new(x, y, w, h)
}

/// Hot-toggles mouse click-through (`WS_EX_LAYERED | WS_EX_TRANSPARENT`) without recreating the
/// window.
///
/// When enabled, `SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA)` is immediately called so
/// the window remains fully opaque (avoiding per-pixel transparent swapchains).
pub fn set_click_through(hwnd: isize, enabled: bool) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };

    let toggle_bits = (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize;
    // SAFETY: Valid HWND passed to `GetWindowLongPtrW` / `SetWindowLongPtrW` / `SetLayeredWindowAttributes`.
    unsafe {
        let cur_ex = GetWindowLongPtrW(handle, GWL_EXSTYLE);
        let new_ex = if enabled {
            cur_ex | toggle_bits
        } else {
            cur_ex & !toggle_bits
        };
        SetWindowLongPtrW(handle, GWL_EXSTYLE, new_ex);

        if enabled {
            if let Err(err) = SetLayeredWindowAttributes(handle, COLORREF(0), 255, LWA_ALPHA) {
                log::warn!("SetLayeredWindowAttributes(alpha=255) failed: {err}");
            }
        }

        let _ = SetWindowPos(
            handle,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

/// Returns `true` if `WS_EX_TRANSPARENT` is currently active on `hwnd`.
pub fn is_click_through(hwnd: isize) -> bool {
    let Some(handle) = to_hwnd(hwnd) else {
        return false;
    };
    // SAFETY: Valid HWND passed to `GetWindowLongPtrW`.
    let ex = unsafe { GetWindowLongPtrW(handle, GWL_EXSTYLE) };
    (ex & (WS_EX_TRANSPARENT.0 as isize)) != 0
}

/// Sets whole-window opacity via `WS_EX_LAYERED` + `LWA_ALPHA` (for fullscreen fade-out / fade-in).
///
/// Passing `alpha = 255` keeps the window completely opaque.
pub fn set_window_alpha(hwnd: isize, alpha: u8) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };

    // SAFETY: Valid HWND passed to Win32 layered-window APIs.
    unsafe {
        let cur_ex = GetWindowLongPtrW(handle, GWL_EXSTYLE);
        if (cur_ex & (WS_EX_LAYERED.0 as isize)) == 0 {
            SetWindowLongPtrW(handle, GWL_EXSTYLE, cur_ex | (WS_EX_LAYERED.0 as isize));
        }

        if let Err(err) = SetLayeredWindowAttributes(handle, COLORREF(0), alpha, LWA_ALPHA) {
            log::warn!("SetLayeredWindowAttributes(alpha={alpha}) failed: {err}");
        }
    }
}

/// Places `hwnd` in the `HWND_TOPMOST` z-order band without moving, resizing, or activating it.
/// Intended for Overlay mode (including periodic self-healing).
pub fn ensure_topmost(hwnd: isize) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };

    // SAFETY: Valid HWND and predefined `HWND_TOPMOST` sentinel passed to `SetWindowPos`.
    if let Err(err) = unsafe {
        SetWindowPos(
            handle,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    } {
        log::warn!("SetWindowPos(HWND_TOPMOST) failed: {err}");
    }
}

/// Removes `hwnd` from the `HWND_TOPMOST` band without moving, resizing, or activating it
/// (used when switching from Overlay mode back to AppBar mode).
pub fn clear_topmost(hwnd: isize) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };

    // SAFETY: Valid HWND and predefined `HWND_NOTOPMOST` sentinel passed to `SetWindowPos`.
    if let Err(err) = unsafe {
        SetWindowPos(
            handle,
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    } {
        log::warn!("SetWindowPos(HWND_NOTOPMOST) failed: {err}");
    }
}

/// Moves and resizes `hwnd` to `rect` without changing z-order or stealing focus.
pub fn set_window_rect(hwnd: isize, rect: RectI) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };

    // SAFETY: Valid HWND passed to `SetWindowPos`.
    if let Err(err) = unsafe {
        SetWindowPos(
            handle,
            None,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    } {
        log::warn!("SetWindowPos(rect={rect:?}) failed: {err}");
    }
}

/// Shows `hwnd` without activating it or stealing foreground focus.
pub fn show_window_no_activate(hwnd: isize) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };
    // SAFETY: Valid HWND passed to `ShowWindow`.
    unsafe {
        let _ = ShowWindow(handle, SW_SHOWNOACTIVATE);
    }
}

/// Hides `hwnd`.
pub fn hide_window(hwnd: isize) {
    let Some(handle) = to_hwnd(hwnd) else {
        return;
    };
    // SAFETY: Valid HWND passed to `ShowWindow`.
    unsafe {
        let _ = ShowWindow(handle, SW_HIDE);
    }
}

/// Computes the target strip rectangle on `monitor` for `height_px` and `anchor`,
/// preserving negative virtual-desktop coordinates.
pub fn compute_strip_rect(monitor: &MonitorRect, height_px: i32, anchor: Anchor) -> RectI {
    let h = height_px.clamp(1, monitor.height.max(1));
    match anchor {
        Anchor::Top => RectI::new(monitor.x, monitor.y, monitor.width, h),
        Anchor::Bottom => RectI::new(monitor.x, monitor.y + monitor.height - h, monitor.width, h),
    }
}

#[inline]
fn to_hwnd(hwnd: isize) -> Option<HWND> {
    if hwnd == 0 {
        None
    } else {
        Some(HWND(hwnd as *mut c_void))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_strip_rect_supports_negative_origin() {
        let mon = MonitorRect {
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
        };

        assert_eq!(
            compute_strip_rect(&mon, 200, Anchor::Top),
            RectI::new(-1440, -572, 1440, 200)
        );
        assert_eq!(
            compute_strip_rect(&mon, 200, Anchor::Bottom),
            RectI::new(-1440, 1788, 1440, 200)
        );
    }

    #[test]
    fn null_hwnd_operations_are_safe_noops() {
        apply_strip_base_styles(0);
        set_click_through(0, true);
        set_click_through(0, false);
        assert!(!is_click_through(0));
        set_window_alpha(0, 128);
        ensure_topmost(0);
        clear_topmost(0);
        set_window_rect(0, RectI::new(0, 0, 100, 100));
        show_window_no_activate(0);
        hide_window(0);
    }

    #[test]
    fn live_hwnd_style_toggles_work_without_recreating_window() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW,
        };

        // Create a temporary overlapped window using built-in "STATIC" class to verify our style
        // helpers strip decorations, apply TOOLWINDOW/NOACTIVATE, toggle click-through, and
        // toggle topmost cleanly on a real Win32 HWND.
        // SAFETY: Standard Win32 CreateWindowExW / DestroyWindow on built-in "STATIC" class.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                w!("STATIC"),
                w!("vigil_style_test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                100,
                40,
                None,
                None,
                None,
                None,
            )
        }
        .expect("CreateWindowExW for test window");
        let raw = hwnd.0 as isize;

        apply_strip_base_styles(raw);
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(style & WS_POPUP.0, 0);
        assert_eq!(style & WS_CAPTION.0, 0);
        assert_eq!(style & WS_THICKFRAME.0, 0);
        assert_ne!(ex & WS_EX_TOOLWINDOW.0, 0);
        assert_ne!(ex & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(ex & WS_EX_APPWINDOW.0, 0);

        set_click_through(raw, true);
        assert!(is_click_through(raw));
        let ex_ct = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(ex_ct & WS_EX_LAYERED.0, 0);
        assert_ne!(ex_ct & WS_EX_TRANSPARENT.0, 0);

        set_click_through(raw, false);
        assert!(!is_click_through(raw));
        let ex_no_ct = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_eq!(ex_no_ct & WS_EX_TRANSPARENT.0, 0);
        assert_eq!(ex_no_ct & WS_EX_LAYERED.0, 0);

        set_window_alpha(raw, 180);
        let ex_alpha = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(ex_alpha & WS_EX_LAYERED.0, 0);
        set_window_alpha(raw, 255);

        ensure_topmost(raw);
        let ex_top = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(ex_top & WS_EX_TOPMOST.0, 0);

        clear_topmost(raw);
        let ex_notop = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
        assert_eq!(ex_notop & WS_EX_TOPMOST.0, 0);

        // SAFETY: Destroying the test window we created.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
