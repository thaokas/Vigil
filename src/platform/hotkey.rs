use std::ffi::c_void;

use thiserror::Error;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT,
    VK_LEFT, VK_NEXT, VK_NUMPAD0, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6,
    VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE, VK_PRIOR,
    VK_RETURN, VK_RIGHT, VK_SNAPSHOT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;

use crate::config::HotkeysConfig;
use crate::platform::PlatformEvent;

/// Win32 `RegisterHotKey` ID for toggling Overlay click-through / interactive mode.
pub const HOTKEY_ID_TOGGLE_INTERACT: i32 = 1;
/// Win32 `RegisterHotKey` ID for toggling status-strip visibility.
pub const HOTKEY_ID_TOGGLE_VISIBLE: i32 = 2;
/// Win32 `RegisterHotKey` ID for gracefully quitting the application.
pub const HOTKEY_ID_QUIT: i32 = 3;

/// Errors returned when parsing a human-readable hotkey specification string.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum HotkeyError {
    #[error("hotkey string is empty")]
    Empty,
    #[error("hotkey contains an empty token around '+'")]
    EmptyToken,
    #[error("hotkey must contain at least one modifier (Ctrl, Alt, Shift, or Win)")]
    MissingModifier,
    #[error("hotkey is missing a primary key")]
    MissingKey,
    #[error("hotkey specifies more than one primary key")]
    MultipleKeys,
    #[error("unknown hotkey token: `{0}`")]
    UnknownToken(String),
}

/// Parses a string hotkey specification (e.g. `"Ctrl+Alt+D"`, `"Win+Shift+H"`,
/// `"Ctrl+Alt+Q"`) into Win32 `(MOD_*, VK_*)` bitmasks.
///
/// - Parsing is case-insensitive and ignores surrounding whitespace around `+`.
/// - Returns pure modifier bits (`MOD_ALT`, `MOD_CONTROL`, `MOD_SHIFT`, `MOD_WIN`);
///   `MOD_NOREPEAT` is applied automatically during [`HotkeyManager::register_all`].
/// - Requires at least one modifier and exactly one primary key so a misconfigured
///   entry can never hijack plain typing globally.
pub fn parse_hotkey(spec: &str) -> Result<(u32, u32), HotkeyError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(HotkeyError::Empty);
    }

    let mut mods: u32 = 0;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let token = raw_part.trim();
        if token.is_empty() {
            return Err(HotkeyError::EmptyToken);
        }

        if let Some(mod_bit) = parse_modifier(token) {
            mods |= mod_bit;
            continue;
        }

        if let Some(key_code) = parse_virtual_key(token) {
            if vk.is_some() {
                return Err(HotkeyError::MultipleKeys);
            }
            vk = Some(key_code);
            continue;
        }

        return Err(HotkeyError::UnknownToken(token.to_string()));
    }

    let Some(primary_vk) = vk else {
        return Err(HotkeyError::MissingKey);
    };
    if mods == 0 {
        return Err(HotkeyError::MissingModifier);
    }

    Ok((mods, primary_vk))
}

fn parse_modifier(token: &str) -> Option<u32> {
    match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(MOD_CONTROL.0),
        "alt" | "menu" => Some(MOD_ALT.0),
        "shift" => Some(MOD_SHIFT.0),
        "win" | "windows" | "super" | "meta" => Some(MOD_WIN.0),
        _ => None,
    }
}

fn parse_virtual_key(token: &str) -> Option<u32> {
    let bytes = token.as_bytes();
    if bytes.len() == 1 {
        let ch = bytes[0];
        if ch.is_ascii_alphabetic() {
            return Some(ch.to_ascii_uppercase() as u32);
        }
        if ch.is_ascii_digit() {
            return Some(ch as u32);
        }
        return match ch {
            b'`' | b'~' => Some(VK_OEM_3.0 as u32),
            b'-' | b'_' => Some(VK_OEM_MINUS.0 as u32),
            b'=' => Some(VK_OEM_PLUS.0 as u32),
            b'[' => Some(VK_OEM_4.0 as u32),
            b']' => Some(VK_OEM_6.0 as u32),
            b'\\' => Some(VK_OEM_5.0 as u32),
            b';' => Some(VK_OEM_1.0 as u32),
            b'\'' => Some(VK_OEM_7.0 as u32),
            b',' => Some(VK_OEM_COMMA.0 as u32),
            b'.' => Some(VK_OEM_PERIOD.0 as u32),
            b'/' => Some(VK_OEM_2.0 as u32),
            _ => None,
        };
    }

    let lower = token.to_ascii_lowercase();

    // Function keys F1..=F24
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(VK_F1.0 as u32 + (n - 1));
            }
        }
    }

    // Numpad digits Num0..=Num9
    if let Some(rest) = lower.strip_prefix("num") {
        if let Ok(n) = rest.parse::<u32>() {
            if n <= 9 {
                return Some(VK_NUMPAD0.0 as u32 + n);
            }
        }
    }

    match lower.as_str() {
        "esc" | "escape" => Some(VK_ESCAPE.0 as u32),
        "space" | "spacebar" => Some(VK_SPACE.0 as u32),
        "tab" => Some(VK_TAB.0 as u32),
        "enter" | "return" => Some(VK_RETURN.0 as u32),
        "backspace" | "back" => Some(VK_BACK.0 as u32),
        "del" | "delete" => Some(VK_DELETE.0 as u32),
        "ins" | "insert" => Some(VK_INSERT.0 as u32),
        "home" => Some(VK_HOME.0 as u32),
        "end" => Some(VK_END.0 as u32),
        "pgup" | "pageup" => Some(VK_PRIOR.0 as u32),
        "pgdn" | "pagedown" => Some(VK_NEXT.0 as u32),
        "up" => Some(VK_UP.0 as u32),
        "down" => Some(VK_DOWN.0 as u32),
        "left" => Some(VK_LEFT.0 as u32),
        "right" => Some(VK_RIGHT.0 as u32),
        "pause" => Some(VK_PAUSE.0 as u32),
        "printscreen" | "prtsc" => Some(VK_SNAPSHOT.0 as u32),
        "grave" | "tilde" => Some(VK_OEM_3.0 as u32),
        "minus" => Some(VK_OEM_MINUS.0 as u32),
        "plus" | "equals" | "equal" => Some(VK_OEM_PLUS.0 as u32),
        "comma" => Some(VK_OEM_COMMA.0 as u32),
        "period" => Some(VK_OEM_PERIOD.0 as u32),
        "slash" => Some(VK_OEM_2.0 as u32),
        "backslash" => Some(VK_OEM_5.0 as u32),
        "semicolon" => Some(VK_OEM_1.0 as u32),
        "quote" | "apostrophe" => Some(VK_OEM_7.0 as u32),
        "lbracket" => Some(VK_OEM_4.0 as u32),
        "rbracket" => Some(VK_OEM_6.0 as u32),
        _ => None,
    }
}

/// Maps a Win32 `WM_HOTKEY` hotkey ID (`wparam as i32`) to its [`PlatformEvent`].
pub fn hotkey_id_to_event(id: i32) -> Option<PlatformEvent> {
    match id {
        HOTKEY_ID_TOGGLE_INTERACT => Some(PlatformEvent::HotkeyToggleInteract),
        HOTKEY_ID_TOGGLE_VISIBLE => Some(PlatformEvent::HotkeyToggleVisible),
        HOTKEY_ID_QUIT => Some(PlatformEvent::HotkeyQuit),
        _ => None,
    }
}

/// Translates a `WM_HOTKEY` window message into a [`PlatformEvent`].
pub fn handle_hotkey_message(msg: u32, wparam: usize) -> Option<PlatformEvent> {
    if msg != WM_HOTKEY {
        return None;
    }
    hotkey_id_to_event(wparam as i32)
}

/// Manages Win32 global hotkeys bound to a message/window handle.
///
/// - Registration failures (invalid syntax or hotkey already occupied by another
///   program) **never panic**; instead they are collected and returned as warning
///   messages suitable for tray balloon notifications.
/// - Re-registering on config hot-reload unregisters all previous bindings first.
/// - `Drop` automatically unregisters all active hotkeys.
#[derive(Debug)]
pub struct HotkeyManager {
    hwnd: isize,
    registered_ids: Vec<i32>,
}

impl HotkeyManager {
    /// Creates an empty `HotkeyManager` bound to `hwnd`.
    pub fn new(hwnd: isize) -> Self {
        Self {
            hwnd,
            registered_ids: Vec::new(),
        }
    }

    /// Registers all three configured hotkeys on `hwnd`, first unregistering any
    /// previously active bindings (safe for config hot-reload).
    ///
    /// Returns a list of human-readable warnings for any hotkey that failed to
    /// parse or conflicted with another application. Empty `Vec` means all
    /// configured hotkeys succeeded.
    pub fn register_all(&mut self, cfg: &HotkeysConfig) -> Vec<String> {
        self.unregister_all();

        let mut warnings = Vec::new();
        if self.hwnd == 0 {
            let msg = "无法注册全局热键：窗口句柄为空".to_string();
            log::warn!("{msg}");
            warnings.push(msg);
            return warnings;
        }

        let bindings = [
            (
                HOTKEY_ID_TOGGLE_INTERACT,
                "toggle_interact",
                cfg.toggle_interact.as_str(),
            ),
            (
                HOTKEY_ID_TOGGLE_VISIBLE,
                "toggle_visible",
                cfg.toggle_visible.as_str(),
            ),
            (HOTKEY_ID_QUIT, "quit", cfg.quit.as_str()),
        ];

        let hwnd = HWND(self.hwnd as *mut c_void);
        for (id, label, spec) in bindings {
            let trimmed = spec.trim();
            if trimmed.is_empty() {
                // Empty string disables that hotkey intentionally.
                continue;
            }

            let (mods, vk) = match parse_hotkey(trimmed) {
                Ok(parsed) => parsed,
                Err(err) => {
                    let msg = format!("热键 {label} (`{trimmed}`) 格式无效：{err}");
                    log::warn!("{msg}");
                    warnings.push(msg);
                    continue;
                }
            };

            let flags = HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT;
            // SAFETY: `hwnd` is a valid non-null window handle owned by this thread/process.
            match unsafe { RegisterHotKey(Some(hwnd), id, flags, vk) } {
                Ok(()) => {
                    self.registered_ids.push(id);
                }
                Err(err) => {
                    let msg = format!(
                        "全局热键 {label} (`{trimmed}`) 注册失败（可能已被其他软件占用）：{err}"
                    );
                    log::warn!("{msg}");
                    warnings.push(msg);
                }
            }
        }

        warnings
    }

    /// Alias for [`Self::register_all`], intended for configuration hot-reload paths.
    pub fn reload(&mut self, cfg: &HotkeysConfig) -> Vec<String> {
        self.register_all(cfg)
    }

    /// Returns the number of currently registered hotkeys.
    pub fn registered_count(&self) -> usize {
        self.registered_ids.len()
    }

    /// Returns `true` if the given hotkey ID is currently registered.
    pub fn is_registered(&self, id: i32) -> bool {
        self.registered_ids.contains(&id)
    }

    /// Unregisters all currently registered hotkeys. Idempotent.
    pub fn unregister_all(&mut self) {
        if self.hwnd == 0 {
            self.registered_ids.clear();
            return;
        }
        let hwnd = HWND(self.hwnd as *mut c_void);
        for id in self.registered_ids.drain(..) {
            // SAFETY: `hwnd` and `id` were previously registered via `RegisterHotKey`.
            if let Err(err) = unsafe { UnregisterHotKey(Some(hwnd), id) } {
                log::debug!("UnregisterHotKey(id={id}) returned: {err}");
            }
        }
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F12, VK_F24};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };

    #[test]
    fn parse_hotkey_valid_combinations() {
        assert_eq!(
            parse_hotkey("Ctrl+Alt+D"),
            Ok((MOD_CONTROL.0 | MOD_ALT.0, b'D' as u32))
        );
        assert_eq!(
            parse_hotkey("Win+Shift+H"),
            Ok((MOD_WIN.0 | MOD_SHIFT.0, b'H' as u32))
        );
        assert_eq!(
            parse_hotkey("  ctrl + alt + q  "),
            Ok((MOD_CONTROL.0 | MOD_ALT.0, b'Q' as u32))
        );
        assert_eq!(
            parse_hotkey("Control+Menu+0"),
            Ok((MOD_CONTROL.0 | MOD_ALT.0, b'0' as u32))
        );
        assert_eq!(parse_hotkey("Super+F12"), Ok((MOD_WIN.0, VK_F12.0 as u32)));
        assert_eq!(
            parse_hotkey("Ctrl+Shift+F24"),
            Ok((MOD_CONTROL.0 | MOD_SHIFT.0, VK_F24.0 as u32))
        );
        assert_eq!(
            parse_hotkey("Alt+Space"),
            Ok((MOD_ALT.0, VK_SPACE.0 as u32))
        );
        assert_eq!(
            parse_hotkey("Ctrl+Alt+Esc"),
            Ok((MOD_CONTROL.0 | MOD_ALT.0, VK_ESCAPE.0 as u32))
        );
        assert_eq!(
            parse_hotkey("Ctrl+`"),
            Ok((MOD_CONTROL.0, VK_OEM_3.0 as u32))
        );
    }

    #[test]
    fn parse_hotkey_rejects_invalid_specs() {
        assert_eq!(parse_hotkey(""), Err(HotkeyError::Empty));
        assert_eq!(parse_hotkey("   "), Err(HotkeyError::Empty));
        assert_eq!(parse_hotkey("Ctrl++D"), Err(HotkeyError::EmptyToken));
        assert_eq!(parse_hotkey("+Ctrl+D"), Err(HotkeyError::EmptyToken));
        assert_eq!(parse_hotkey("Ctrl+D+"), Err(HotkeyError::EmptyToken));
        assert_eq!(parse_hotkey("D"), Err(HotkeyError::MissingModifier));
        assert_eq!(parse_hotkey("F12"), Err(HotkeyError::MissingModifier));
        assert_eq!(parse_hotkey("Ctrl+Alt"), Err(HotkeyError::MissingKey));
        assert_eq!(parse_hotkey("Ctrl+A+B"), Err(HotkeyError::MultipleKeys));
        assert_eq!(
            parse_hotkey("Ctrl+F25"),
            Err(HotkeyError::UnknownToken("F25".to_string()))
        );
        assert_eq!(
            parse_hotkey("Ctrl+BogusKey"),
            Err(HotkeyError::UnknownToken("BogusKey".to_string()))
        );
    }

    #[test]
    fn hotkey_message_maps_ids_to_platform_events() {
        assert!(matches!(
            handle_hotkey_message(WM_HOTKEY, HOTKEY_ID_TOGGLE_INTERACT as usize),
            Some(PlatformEvent::HotkeyToggleInteract)
        ));
        assert!(matches!(
            handle_hotkey_message(WM_HOTKEY, HOTKEY_ID_TOGGLE_VISIBLE as usize),
            Some(PlatformEvent::HotkeyToggleVisible)
        ));
        assert!(matches!(
            handle_hotkey_message(WM_HOTKEY, HOTKEY_ID_QUIT as usize),
            Some(PlatformEvent::HotkeyQuit)
        ));
        assert!(handle_hotkey_message(WM_HOTKEY, 99).is_none());
        assert!(handle_hotkey_message(0, HOTKEY_ID_QUIT as usize).is_none());
    }

    #[test]
    fn hotkey_manager_handles_conflicts_and_hot_reload_without_panicking() {
        // Create two temporary hidden windows to exercise real Win32 RegisterHotKey
        // conflict detection and hot-reload unregistration using obscure F22-F24 combos.
        let make_hwnd = || {
            // SAFETY: Standard Win32 CreateWindowExW on built-in "STATIC" class.
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("vigil_hotkey_test"),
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
            .expect("CreateWindowExW for hotkey test")
        };

        let hwnd_a = make_hwnd();
        let hwnd_b = make_hwnd();

        let cfg = HotkeysConfig {
            toggle_interact: "Ctrl+Alt+Shift+F22".to_string(),
            toggle_visible: "Ctrl+Alt+Shift+F23".to_string(),
            quit: "Ctrl+Alt+Shift+F24".to_string(),
        };

        let mut mgr_a = HotkeyManager::new(hwnd_a.0 as isize);
        let warn_a = mgr_a.register_all(&cfg);
        assert!(
            warn_a.is_empty(),
            "first registration should succeed cleanly, got warnings: {warn_a:?}"
        );
        assert_eq!(mgr_a.registered_count(), 3);

        // Second manager attempting to register the exact same hotkeys must NOT panic
        // and must report warnings for all 3 conflicting bindings.
        let mut mgr_b = HotkeyManager::new(hwnd_b.0 as isize);
        let warn_b = mgr_b.register_all(&cfg);
        assert_eq!(warn_b.len(), 3);
        assert_eq!(mgr_b.registered_count(), 0);

        // Hot-reload mgr_a with one invalid hotkey and one disabled (empty) hotkey.
        let reload_cfg = HotkeysConfig {
            toggle_interact: "InvalidKey".to_string(),
            toggle_visible: String::new(),
            quit: "Ctrl+Alt+Shift+F21".to_string(),
        };
        let warn_reload = mgr_a.reload(&reload_cfg);
        assert_eq!(warn_reload.len(), 1);
        assert_eq!(mgr_a.registered_count(), 1);
        assert!(mgr_a.is_registered(HOTKEY_ID_QUIT));

        // Now mgr_b can acquire F22-F24 because mgr_a unregistered them during reload!
        let warn_b_after = mgr_b.register_all(&cfg);
        assert!(
            warn_b_after.is_empty(),
            "hotkeys should be free after reload, got warnings: {warn_b_after:?}"
        );
        assert_eq!(mgr_b.registered_count(), 3);

        drop(mgr_a);
        drop(mgr_b);

        // SAFETY: Destroying temporary test windows.
        unsafe {
            let _ = DestroyWindow(hwnd_a);
            let _ = DestroyWindow(hwnd_b);
        }
    }
}
