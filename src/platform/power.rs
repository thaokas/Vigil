use std::ffi::c_void;

use windows::core::GUID;
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::Power::{
    RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY,
    POWERBROADCAST_SETTING,
};
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_WINDOW_HANDLE, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    PBT_POWERSETTINGCHANGE, WM_DISPLAYCHANGE, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
    WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

use crate::platform::{PlatformEvent, WinError};

/// Windows `GUID_CONSOLE_DISPLAY_STATE` (`{6FE69556-704A-47A0-8F24-C28D936FDA47}`).
///
/// Emits `0` (off), `1` (on), or `2` (dimmed) via `WM_POWERBROADCAST` /
/// `PBT_POWERSETTINGCHANGE`.
pub const GUID_CONSOLE_DISPLAY_STATE: GUID =
    GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);

/// RAII guard for Windows session lock (`WTSRegisterSessionNotification`) and
/// console display power state (`RegisterPowerSettingNotification`) notifications
/// attached to a top-level window HWND.
///
/// Note: Attach to a real top-level window (not `HWND_MESSAGE`) so Windows also
/// delivers broadcast messages such as `WM_DISPLAYCHANGE` and `WM_POWERBROADCAST`.
/// Dropping this guard cleanly unregisters both notification handles.
#[derive(Debug)]
pub struct PowerMonitor {
    hwnd: isize,
    wts_registered: bool,
    power_notify: isize,
}

impl PowerMonitor {
    /// Registers session lock/unlock and console display on/off notifications on `hwnd`.
    ///
    /// If one notification fails (e.g., restricted session) while the other succeeds,
    /// logs a warning and keeps the active registration. Returns `Err` only if `hwnd`
    /// is null or both Win32 registrations fail.
    pub fn register(hwnd: isize) -> Result<Self, WinError> {
        if hwnd == 0 {
            return Err(WinError::Other(
                "cannot register PowerMonitor: hwnd is null".to_string(),
            ));
        }

        let handle = HWND(hwnd as *mut c_void);

        // 1. Register WTS session notifications (lock / unlock) for this session.
        // SAFETY: `handle` is a non-null HWND; `NOTIFY_FOR_THIS_SESSION` is a valid flag.
        let wts_res = unsafe { WTSRegisterSessionNotification(handle, NOTIFY_FOR_THIS_SESSION) };
        let wts_registered = match wts_res {
            Ok(()) => true,
            Err(ref err) => {
                log::warn!("WTSRegisterSessionNotification failed: {err}");
                false
            }
        };

        // 2. Register console display power state notifications (display off / on / dimmed).
        // SAFETY: `HANDLE(handle.0)` is a valid window handle paired with `DEVICE_NOTIFY_WINDOW_HANDLE`,
        // and `&GUID_CONSOLE_DISPLAY_STATE` points to a valid static GUID.
        let power_res = unsafe {
            RegisterPowerSettingNotification(
                HANDLE(handle.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        };
        let (power_notify, power_err) = match power_res {
            Ok(notify) if !notify.is_invalid() => (notify.0, None),
            Ok(_) => (
                0,
                Some(WinError::Other(
                    "RegisterPowerSettingNotification returned null handle".to_string(),
                )),
            ),
            Err(err) => {
                log::warn!("RegisterPowerSettingNotification failed: {err}");
                (
                    0,
                    Some(WinError::Api {
                        api: "RegisterPowerSettingNotification",
                        code: err.code().0 as u32,
                        message: err.message(),
                    }),
                )
            }
        };

        if !wts_registered && power_notify == 0 {
            if let Some(err) = power_err {
                return Err(err);
            }
            if let Err(err) = wts_res {
                return Err(WinError::Api {
                    api: "WTSRegisterSessionNotification",
                    code: err.code().0 as u32,
                    message: err.message(),
                });
            }
        }

        Ok(Self {
            hwnd,
            wts_registered,
            power_notify,
        })
    }

    /// Returns the managed window handle.
    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    /// Returns `true` if `WTSRegisterSessionNotification` is currently active.
    pub fn is_wts_registered(&self) -> bool {
        self.wts_registered
    }

    /// Returns `true` if `RegisterPowerSettingNotification` is currently active.
    pub fn is_display_power_registered(&self) -> bool {
        self.power_notify != 0
    }

    /// Cleanly unregisters all active session and power notifications. Idempotent.
    pub fn unregister(&mut self) {
        if self.wts_registered && self.hwnd != 0 {
            let handle = HWND(self.hwnd as *mut c_void);
            // SAFETY: `handle` was previously registered with `WTSRegisterSessionNotification`.
            if let Err(err) = unsafe { WTSUnRegisterSessionNotification(handle) } {
                log::debug!("WTSUnRegisterSessionNotification returned: {err}");
            }
            self.wts_registered = false;
        }

        if self.power_notify != 0 {
            let notify = HPOWERNOTIFY(self.power_notify);
            // SAFETY: `notify` was returned by `RegisterPowerSettingNotification` and not yet unregistered.
            if let Err(err) = unsafe { UnregisterPowerSettingNotification(notify) } {
                log::debug!("UnregisterPowerSettingNotification returned: {err}");
            }
            self.power_notify = 0;
        }
    }
}

impl Drop for PowerMonitor {
    fn drop(&mut self) {
        self.unregister();
    }
}

/// Translates Windows system lifecycle messages into [`PlatformEvent`] values.
///
/// Intended to be invoked directly from the main top-level window's `WndProc`:
/// - `WM_WTSSESSION_CHANGE` (`WTS_SESSION_LOCK` / `WTS_SESSION_UNLOCK`) -> `SessionLocked(bool)`
/// - `WM_POWERBROADCAST` (`PBT_POWERSETTINGCHANGE` with `GUID_CONSOLE_DISPLAY_STATE`) -> `DisplayPowerOff(bool)`
/// - `WM_POWERBROADCAST` (`PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND`) -> `PowerResumed`
/// - `WM_DISPLAYCHANGE` -> `DisplayChanged`
pub fn handle_system_message(msg: u32, wparam: usize, lparam: isize) -> Option<PlatformEvent> {
    match msg {
        WM_WTSSESSION_CHANGE => match wparam as u32 {
            WTS_SESSION_LOCK => Some(PlatformEvent::SessionLocked(true)),
            WTS_SESSION_UNLOCK => Some(PlatformEvent::SessionLocked(false)),
            _ => None,
        },
        WM_POWERBROADCAST => match wparam as u32 {
            PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => Some(PlatformEvent::PowerResumed),
            PBT_POWERSETTINGCHANGE => decode_power_setting_lparam(lparam),
            _ => None,
        },
        WM_DISPLAYCHANGE => Some(PlatformEvent::DisplayChanged),
        _ => None,
    }
}

/// Pure helper that interprets a `GUID_CONSOLE_DISPLAY_STATE` payload value:
/// - `0` => display off (`DisplayPowerOff(true)`)
/// - `1` (on) or `2` (dimmed) => display active (`DisplayPowerOff(false)`)
pub fn parse_console_display_state(state: u32) -> Option<PlatformEvent> {
    match state {
        0 => Some(PlatformEvent::DisplayPowerOff(true)),
        1 | 2 => Some(PlatformEvent::DisplayPowerOff(false)),
        _ => None,
    }
}

fn decode_power_setting_lparam(lparam: isize) -> Option<PlatformEvent> {
    if lparam == 0 {
        return None;
    }

    // SAFETY: For `WM_POWERBROADCAST` with `PBT_POWERSETTINGCHANGE`, Windows passes a
    // valid pointer to a `POWERBROADCAST_SETTING` struct for the duration of the message.
    let setting_ptr = lparam as *const POWERBROADCAST_SETTING;
    let (guid, data_len) = unsafe { ((*setting_ptr).PowerSetting, (*setting_ptr).DataLength) };

    if guid != GUID_CONSOLE_DISPLAY_STATE {
        return None;
    }

    let state = if data_len >= 4 {
        // SAFETY: `DataLength >= 4` guarantees at least 4 bytes starting at `setting.Data`.
        unsafe {
            let data_ptr = std::ptr::addr_of!((*setting_ptr).Data).cast::<u32>();
            std::ptr::read_unaligned(data_ptr)
        }
    } else if data_len == 1 {
        // SAFETY: `DataLength == 1` guarantees `Data[0]` is readable.
        unsafe { (*setting_ptr).Data[0] as u32 }
    } else {
        return None;
    };

    parse_console_display_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };

    #[repr(C)]
    struct TestPowerSetting {
        power_setting: GUID,
        data_length: u32,
        data: u32,
    }

    #[test]
    fn handle_system_message_decodes_session_lock_unlock() {
        assert!(matches!(
            handle_system_message(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK as usize, 0),
            Some(PlatformEvent::SessionLocked(true))
        ));
        assert!(matches!(
            handle_system_message(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK as usize, 0),
            Some(PlatformEvent::SessionLocked(false))
        ));
        assert!(handle_system_message(WM_WTSSESSION_CHANGE, 0x1, 0).is_none());
    }

    #[test]
    fn handle_system_message_decodes_power_resume_and_display_change() {
        assert!(matches!(
            handle_system_message(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC as usize, 0),
            Some(PlatformEvent::PowerResumed)
        ));
        assert!(matches!(
            handle_system_message(WM_POWERBROADCAST, PBT_APMRESUMESUSPEND as usize, 0),
            Some(PlatformEvent::PowerResumed)
        ));
        assert!(matches!(
            handle_system_message(WM_DISPLAYCHANGE, 32, 0),
            Some(PlatformEvent::DisplayChanged)
        ));
        assert!(handle_system_message(0, 0, 0).is_none());
    }

    #[test]
    fn handle_system_message_decodes_console_display_power_setting() {
        let off = TestPowerSetting {
            power_setting: GUID_CONSOLE_DISPLAY_STATE,
            data_length: 4,
            data: 0,
        };
        assert!(matches!(
            handle_system_message(
                WM_POWERBROADCAST,
                PBT_POWERSETTINGCHANGE as usize,
                (&off as *const TestPowerSetting) as isize
            ),
            Some(PlatformEvent::DisplayPowerOff(true))
        ));

        let on = TestPowerSetting {
            power_setting: GUID_CONSOLE_DISPLAY_STATE,
            data_length: 4,
            data: 1,
        };
        assert!(matches!(
            handle_system_message(
                WM_POWERBROADCAST,
                PBT_POWERSETTINGCHANGE as usize,
                (&on as *const TestPowerSetting) as isize
            ),
            Some(PlatformEvent::DisplayPowerOff(false))
        ));

        let dimmed = TestPowerSetting {
            power_setting: GUID_CONSOLE_DISPLAY_STATE,
            data_length: 4,
            data: 2,
        };
        assert!(matches!(
            handle_system_message(
                WM_POWERBROADCAST,
                PBT_POWERSETTINGCHANGE as usize,
                (&dimmed as *const TestPowerSetting) as isize
            ),
            Some(PlatformEvent::DisplayPowerOff(false))
        ));

        let other_guid = TestPowerSetting {
            power_setting: GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888),
            data_length: 4,
            data: 0,
        };
        assert!(handle_system_message(
            WM_POWERBROADCAST,
            PBT_POWERSETTINGCHANGE as usize,
            (&other_guid as *const TestPowerSetting) as isize
        )
        .is_none());

        assert!(
            handle_system_message(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE as usize, 0).is_none()
        );
    }

    #[test]
    fn power_monitor_register_rejects_null_hwnd() {
        assert!(PowerMonitor::register(0).is_err());
    }

    #[test]
    fn power_monitor_registers_and_unregisters_cleanly_on_live_hwnd() {
        // SAFETY: Standard Win32 CreateWindowExW on built-in "STATIC" class.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("vigil_power_test"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        }
        .expect("CreateWindowExW for power test");

        let mut monitor = PowerMonitor::register(hwnd.0 as isize)
            .expect("PowerMonitor::register should succeed on live HWND");
        assert!(monitor.is_wts_registered() || monitor.is_display_power_registered());

        monitor.unregister();
        assert!(!monitor.is_wts_registered());
        assert!(!monitor.is_display_power_registered());
        // Idempotent second unregister + Drop must not panic.
        monitor.unregister();
        drop(monitor);

        // SAFETY: Destroying the temporary test window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
