use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Once;

use windows::core::w;
use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, RECT};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABE_BOTTOM, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    RegisterWindowMessageW, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER, WM_APP,
};

use crate::config::Anchor;
use crate::platform::{MonitorRect, RectI, WinError};

/// Fallback callback message ID if `RegisterWindowMessageW` returns 0.
const FALLBACK_APPBAR_CALLBACK_MSG: u32 = WM_APP + 0x10;

/// Global active AppBar HWND tracked for emergency cleanup inside the panic hook.
static ACTIVE_APPBAR_HWND: AtomicIsize = AtomicIsize::new(0);
static PANIC_HOOK_ONCE: Once = Once::new();

/// RAII guard for a Windows Application Desktop Toolbar (AppBar) reservation.
///
/// Reserves an edge band (`Top` or `Bottom`) on the target monitor so maximized windows
/// automatically stay clear of the status strip. Guarantees cleanup via both `Drop` and an
/// optional global panic hook (`install_appbar_panic_hook`).
#[derive(Debug)]
pub struct AppBarGuard {
    hwnd: isize,
    registered: bool,
    callback_msg: u32,
}

impl AppBarGuard {
    /// Creates an unregistered `AppBarGuard` for `hwnd` using a process-unique callback message.
    pub fn new(hwnd: isize) -> Self {
        Self {
            hwnd,
            registered: false,
            callback_msg: default_callback_message(),
        }
    }

    /// Creates an unregistered `AppBarGuard` with a caller-supplied callback message ID.
    pub fn with_callback_msg(hwnd: isize, callback_msg: u32) -> Self {
        Self {
            hwnd,
            registered: false,
            callback_msg,
        }
    }

    /// Returns the managed raw HWND.
    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    /// Returns `true` if `ABM_NEW` has succeeded and `ABM_REMOVE` has not yet been called.
    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// Returns the window message ID used for `ABN_*` AppBar notifications (e.g. `ABN_POSCHANGED`).
    pub fn callback_msg(&self) -> u32 {
        self.callback_msg
    }

    /// Registers the AppBar with Explorer (if not already registered), negotiates a reserved
    /// work-area band on `monitor` via `ABM_QUERYPOS` + `ABM_SETPOS`, and moves the window to the
    /// approved rectangle without activating it.
    pub fn register(
        &mut self,
        monitor: &MonitorRect,
        height_px: i32,
        anchor: Anchor,
    ) -> Result<RectI, WinError> {
        if self.hwnd == 0 {
            return Err(WinError::Other(
                "cannot register AppBar: hwnd is null".to_string(),
            ));
        }
        if height_px <= 0 {
            return Err(WinError::Other(format!(
                "cannot register AppBar: height_px must be > 0 (got {height_px})"
            )));
        }

        if !self.registered {
            let mut abd = self.base_data();
            // SAFETY: `abd` is properly initialized with `cbSize = size_of::<APPBARDATA>()`.
            let res = unsafe { SHAppBarMessage(ABM_NEW, &mut abd) };
            if res == 0 {
                return Err(last_win_error("SHAppBarMessage(ABM_NEW)"));
            }
            self.registered = true;
            ACTIVE_APPBAR_HWND.store(self.hwnd, Ordering::SeqCst);
        }

        match self.apply_position(monitor, height_px, anchor) {
            Ok(rect) => Ok(rect),
            Err(err) => {
                // Roll back registration if positioning failed so we never leak a reservation.
                self.unregister();
                Err(err)
            }
        }
    }

    /// Re-negotiates and re-applies the AppBar band position (for `WM_DISPLAYCHANGE` /
    /// `ABN_POSCHANGED`). No-op if the AppBar is not currently registered.
    pub fn reposition(
        &mut self,
        monitor: &MonitorRect,
        height_px: i32,
        anchor: Anchor,
    ) -> Result<RectI, WinError> {
        if !self.registered {
            return Err(WinError::Other(
                "cannot reposition AppBar: not registered".to_string(),
            ));
        }
        if height_px <= 0 {
            return Err(WinError::Other(format!(
                "cannot reposition AppBar: height_px must be > 0 (got {height_px})"
            )));
        }

        self.apply_position(monitor, height_px, anchor)
    }

    /// Unregisters the AppBar via `ABM_REMOVE`, restoring the monitor work area. Idempotent.
    pub fn unregister(&mut self) {
        if !self.registered || self.hwnd == 0 {
            self.registered = false;
            return;
        }

        raw_abm_remove(self.hwnd);
        self.registered = false;
        let _ =
            ACTIVE_APPBAR_HWND.compare_exchange(self.hwnd, 0, Ordering::SeqCst, Ordering::SeqCst);
    }

    fn base_data(&self) -> APPBARDATA {
        APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: HWND(self.hwnd as *mut c_void),
            uCallbackMessage: self.callback_msg,
            uEdge: ABE_TOP,
            rc: RECT::default(),
            lParam: LPARAM(0),
        }
    }

    fn apply_position(
        &mut self,
        monitor: &MonitorRect,
        height_px: i32,
        anchor: Anchor,
    ) -> Result<RectI, WinError> {
        let edge = match anchor {
            Anchor::Top => ABE_TOP,
            Anchor::Bottom => ABE_BOTTOM,
        };

        let mut abd = self.base_data();
        abd.uEdge = edge;
        abd.rc = RECT {
            left: monitor.x,
            top: monitor.y,
            right: monitor.x + monitor.width,
            bottom: monitor.y + monitor.height,
        };

        // 1. Ask Explorer for the available bounding rectangle on this monitor/edge.
        // SAFETY: `abd` is fully initialized with valid `cbSize` and `hWnd`.
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
        }

        // 2. Clamp the opposite edge to the requested band height.
        let queried = RectI::from_ltrb(abd.rc.left, abd.rc.top, abd.rc.right, abd.rc.bottom);
        let desired = compute_appbar_rect(queried, height_px, anchor);
        abd.rc = RECT {
            left: desired.left(),
            top: desired.top(),
            right: desired.right(),
            bottom: desired.bottom(),
        };

        // 3. Commit the final rectangle with Explorer.
        // SAFETY: `abd` is fully initialized with valid `cbSize`, `hWnd`, `uEdge`, and `rc`.
        unsafe {
            SHAppBarMessage(ABM_SETPOS, &mut abd);
        }

        let final_rect = RectI::from_ltrb(abd.rc.left, abd.rc.top, abd.rc.right, abd.rc.bottom);
        if final_rect.width <= 0 || final_rect.height <= 0 {
            return Err(WinError::Other(format!(
                "SHAppBarMessage(ABM_SETPOS) returned degenerate rect: {final_rect:?}"
            )));
        }

        // 4. Move and size the window to match the approved rectangle without stealing focus.
        // SAFETY: `abd.hWnd` is the managed HWND; `SetWindowPos` moves/resizes it safely.
        unsafe {
            SetWindowPos(
                abd.hWnd,
                None,
                final_rect.x,
                final_rect.y,
                final_rect.width,
                final_rect.height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .map_err(|e| WinError::Api {
            api: "SetWindowPos",
            code: e.code().0 as u32,
            message: e.message(),
        })?;

        log::info!(
            "AppBar positioned on '{}' ({:?}): x={}, y={}, {}x{}",
            monitor.device_name,
            anchor,
            final_rect.x,
            final_rect.y,
            final_rect.width,
            final_rect.height
        );

        Ok(final_rect)
    }
}

impl Drop for AppBarGuard {
    fn drop(&mut self) {
        self.unregister();
    }
}

/// Records `hwnd` as the active AppBar and installs a global panic hook that forcibly invokes
/// `SHAppBarMessage(ABM_REMOVE)` before delegating to the previous panic hook.
///
/// Safe to call multiple times: the hook itself is registered at most once, while subsequent calls
/// update the tracked `AtomicIsize` HWND. This works even under `panic = "abort"` release builds
/// where `Drop` does not run.
pub fn install_appbar_panic_hook(hwnd: isize) {
    ACTIVE_APPBAR_HWND.store(hwnd, Ordering::SeqCst);

    PANIC_HOOK_ONCE.call_once(|| {
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let active = ACTIVE_APPBAR_HWND.swap(0, Ordering::SeqCst);
            if active != 0 {
                raw_abm_remove(active);
                eprintln!("[vigil] AppBar panic hook executed ABM_REMOVE for hwnd={active:#x}");
            }
            prev_hook(info);
        }));
    });
}

/// Pure helper that constrains a `ABM_QUERYPOS`-returned bounding rectangle to `height_px`
/// anchored at `Top` or `Bottom`, preserving negative monitor coordinates.
pub fn compute_appbar_rect(queried: RectI, height_px: i32, anchor: Anchor) -> RectI {
    let clamped_h = height_px.clamp(1, queried.height.max(1));
    match anchor {
        Anchor::Top => RectI::new(queried.x, queried.y, queried.width, clamped_h),
        Anchor::Bottom => RectI::new(
            queried.x,
            queried.bottom() - clamped_h,
            queried.width,
            clamped_h,
        ),
    }
}

fn default_callback_message() -> u32 {
    // SAFETY: Static null-terminated wide string literal passed to `RegisterWindowMessageW`.
    let msg = unsafe { RegisterWindowMessageW(w!("VigilAppBarCallback")) };
    if msg != 0 {
        msg
    } else {
        FALLBACK_APPBAR_CALLBACK_MSG
    }
}

fn raw_abm_remove(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let mut abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: HWND(hwnd as *mut c_void),
        uCallbackMessage: 0,
        uEdge: 0,
        rc: RECT::default(),
        lParam: LPARAM(0),
    };
    // SAFETY: `abd` is properly initialized with `cbSize` and `hWnd`. `ABM_REMOVE` is idempotent.
    unsafe {
        SHAppBarMessage(ABM_REMOVE, &mut abd);
    }
}

fn last_win_error(api: &'static str) -> WinError {
    // SAFETY: `GetLastError` has no preconditions.
    let err = unsafe { GetLastError() };
    WinError::Api {
        api,
        code: err.0,
        message: format!("Win32 error code {}", err.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_appbar_rect_top_and_bottom_with_negative_coords() {
        let queried = RectI::new(-1440, -572, 1440, 2512);

        let top = compute_appbar_rect(queried, 200, Anchor::Top);
        assert_eq!(top, RectI::new(-1440, -572, 1440, 200));
        assert_eq!(top.left(), -1440);
        assert_eq!(top.right(), 0);
        assert_eq!(top.top(), -572);
        assert_eq!(top.bottom(), -372);

        let bottom = compute_appbar_rect(queried, 200, Anchor::Bottom);
        assert_eq!(bottom, RectI::new(-1440, 1740, 1440, 200));
        assert_eq!(bottom.bottom(), -572 + 2512);
    }

    #[test]
    fn compute_appbar_rect_clamps_excessive_height() {
        let queried = RectI::new(0, 0, 1440, 120);
        let top = compute_appbar_rect(queried, 200, Anchor::Top);
        assert_eq!(top.height, 120);
    }

    #[test]
    fn unregister_on_unregistered_guard_is_idempotent() {
        let mut guard = AppBarGuard::new(0);
        assert!(!guard.is_registered());
        guard.unregister();
        guard.unregister();
        assert!(!guard.is_registered());
    }
}
