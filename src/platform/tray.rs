use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, POINT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    GetSystemMetrics, LoadIconW, LoadImageW, PostMessageW, SetForegroundWindow, TrackPopupMenu,
    HICON, HMENU, ICONINFO, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, MF_CHECKED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SM_CXSMICON, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TPM_TOPALIGN, WM_APP, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL,
    WM_RBUTTONUP,
};

use crate::config::{LayoutPreset, WindowMode};
use crate::platform::{MenuState, TrayAction, WinError};
use crate::ui::theme::normalize_theme_name;

/// Custom window message ID sent by the Windows shell for tray icon interactions.
pub const WM_TRAY_ICON: u32 = WM_APP + 0x20;

/// Default `NOTIFYICONDATAW.uID` for the VIGIL tray icon.
pub const DEFAULT_TRAY_UID: u32 = 1;

/// Win32 integer resource ID bound to `assets/icon.ico` by `build.rs` (`1 ICON "..."`).
const APP_ICON_RESOURCE_ID: usize = 1;

// Native Win32 popup menu command IDs (non-zero, since `TrackPopupMenu` returns 0 on cancel).
const CMD_TOGGLE_VISIBLE: u32 = 1001;
const CMD_TOGGLE_PIN: u32 = 1002;
const CMD_MODE_WINDOW: u32 = 1009;
const CMD_MODE_APPBAR: u32 = 1010;
const CMD_MODE_OVERLAY: u32 = 1011;
const CMD_PRESET_FULL: u32 = 1020;
const CMD_PRESET_MINIMAL: u32 = 1021;
const CMD_PRESET_STREAM: u32 = 1022;
const CMD_THEME_PI_LIGHT: u32 = 1060;
const CMD_THEME_PI_DARK: u32 = 1061;
const CMD_THEME_PI_AUTO: u32 = 1062;
const CMD_THEME_STEEL: u32 = 1063;
const CMD_THEME_MONO_AMBER: u32 = 1064;
const CMD_THEME_HIGH_CONTRAST: u32 = 1065;
const CMD_TOGGLE_AUTOSTART: u32 = 1030;
const CMD_OPEN_CONFIG: u32 = 1040;
const CMD_RELOAD_CONFIG: u32 = 1041;
const CMD_ABOUT: u32 = 1050;
const CMD_QUIT: u32 = 1099;

/// High-level tray callback notification decoded from `WM_TRAY_ICON`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayNotification {
    LeftClick,
    LeftDoubleClick,
    ContextMenu,
}

/// Decodes a `WM_TRAY_ICON` window message into a [`TrayNotification`].
pub fn handle_tray_message(msg: u32, lparam: isize) -> Option<TrayNotification> {
    if msg != WM_TRAY_ICON {
        return None;
    }
    let event = (lparam as u32) & 0xFFFF;
    match event {
        WM_RBUTTONUP | WM_CONTEXTMENU => Some(TrayNotification::ContextMenu),
        WM_LBUTTONUP => Some(TrayNotification::LeftClick),
        WM_LBUTTONDBLCLK => Some(TrayNotification::LeftDoubleClick),
        _ => None,
    }
}

/// Maps a native popup menu command ID returned by `TrackPopupMenu` into a [`TrayAction`].
pub fn command_id_to_action(cmd_id: u32) -> Option<TrayAction> {
    match cmd_id {
        CMD_TOGGLE_VISIBLE => Some(TrayAction::ToggleVisible),
        CMD_TOGGLE_PIN => Some(TrayAction::ToggleAlwaysOnTop),
        CMD_MODE_WINDOW => Some(TrayAction::SetWindowMode(WindowMode::Window)),
        CMD_MODE_APPBAR => Some(TrayAction::SetWindowMode(WindowMode::AppBar)),
        CMD_MODE_OVERLAY => Some(TrayAction::SetWindowMode(WindowMode::Overlay)),
        CMD_PRESET_FULL => Some(TrayAction::SetPreset(LayoutPreset::Full)),
        CMD_PRESET_MINIMAL => Some(TrayAction::SetPreset(LayoutPreset::Minimal)),
        CMD_PRESET_STREAM => Some(TrayAction::SetPreset(LayoutPreset::Stream)),
        CMD_THEME_PI_LIGHT => Some(TrayAction::SetTheme("pi-light".to_string())),
        CMD_THEME_PI_DARK => Some(TrayAction::SetTheme("pi-dark".to_string())),
        CMD_THEME_PI_AUTO => Some(TrayAction::SetTheme("pi-auto".to_string())),
        CMD_THEME_STEEL => Some(TrayAction::SetTheme("steel".to_string())),
        CMD_THEME_MONO_AMBER => Some(TrayAction::SetTheme("mono-amber".to_string())),
        CMD_THEME_HIGH_CONTRAST => Some(TrayAction::SetTheme("high-contrast".to_string())),
        CMD_TOGGLE_AUTOSTART => Some(TrayAction::ToggleAutostart),
        CMD_OPEN_CONFIG => Some(TrayAction::OpenConfig),
        CMD_RELOAD_CONFIG => Some(TrayAction::ReloadConfig),
        CMD_ABOUT => Some(TrayAction::About),
        CMD_QUIT => Some(TrayAction::Quit),
        _ => None,
    }
}

/// RAII wrapper for a native Win32 system tray icon created via `Shell_NotifyIconW`.
///
/// Guarantees `Shell_NotifyIconW(NIM_DELETE)` on [`Drop`] so no ghost tray icon
/// lingers in the taskbar after process exit.
#[derive(Debug)]
pub struct TrayIcon {
    hwnd: isize,
    uid: u32,
    hicon: isize,
    owns_icon: bool,
    added: bool,
    callback_msg: u32,
}

impl TrayIcon {
    /// Creates and registers a system tray icon attached to `hwnd`.
    ///
    /// Synthesizes a built-in 16×16/32×32 minimalist VIGIL icon when no external
    /// `.ico` resource is supplied (falling back to `IDI_APPLICATION` if GDI fails).
    pub fn new(hwnd: isize, tooltip: &str) -> Result<Self, WinError> {
        Self::with_id(hwnd, DEFAULT_TRAY_UID, tooltip)
    }

    /// Creates and registers a system tray icon with an explicit `uid` (useful for tests
    /// or multiple distinct icons on the same HWND).
    pub fn with_id(hwnd: isize, uid: u32, tooltip: &str) -> Result<Self, WinError> {
        if hwnd == 0 {
            return Err(WinError::Other(
                "cannot create TrayIcon: hwnd is null".to_string(),
            ));
        }

        let icon_size = preferred_tray_icon_size();
        let (hicon, owns_icon) = match load_embedded_app_icon(icon_size)
            .or_else(|| create_fallback_icon(icon_size))
        {
            Some(icon) => (icon, true),
            None => {
                // SAFETY: `IDI_APPLICATION` is a valid predefined system icon resource.
                let stock =
                    unsafe { LoadIconW(None, IDI_APPLICATION) }.map_err(|err| WinError::Api {
                        api: "LoadIconW",
                        code: err.code().0 as u32,
                        message: err.message(),
                    })?;
                (stock, false)
            }
        };

        let mut tray = Self {
            hwnd,
            uid,
            hicon: hicon.0 as isize,
            owns_icon,
            added: false,
            callback_msg: WM_TRAY_ICON,
        };

        tray.add_to_shell(tooltip)?;
        Ok(tray)
    }

    /// Re-registers the tray icon with the shell (e.g., after receiving `TaskbarCreated`
    /// when Explorer restarts).
    pub fn recreate(&mut self, tooltip: &str) -> Result<(), WinError> {
        self.added = false;
        self.add_to_shell(tooltip)
    }

    /// Updates the hover tooltip text on the tray icon.
    pub fn set_tooltip(&self, tooltip: &str) -> Result<(), WinError> {
        if !self.added || self.hwnd == 0 {
            return Ok(());
        }
        let nid = build_tooltip_nid(self.hwnd, self.uid, tooltip);

        // SAFETY: `nid` is fully initialized with `cbSize = size_of::<NOTIFYICONDATAW>()`.
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
            return Err(last_win_error("Shell_NotifyIconW(NIM_MODIFY/TIP)"));
        }
        Ok(())
    }

    /// Displays a Windows tray balloon / toast notification (used for config parse
    /// errors and global hotkey registration conflicts).
    pub fn show_balloon(&self, title: &str, msg: &str) {
        if !self.added || self.hwnd == 0 {
            return;
        }
        let nid = build_balloon_nid(self.hwnd, self.uid, title, msg);

        // SAFETY: `nid` is properly initialized with NUL-terminated UTF-16 info strings.
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
            log::warn!("Shell_NotifyIconW(NIM_MODIFY/INFO) failed to show balloon");
        }
    }

    /// Returns `true` if the tray icon is currently registered with Explorer.
    pub fn is_added(&self) -> bool {
        self.added
    }

    /// Returns the tray callback message ID (`WM_TRAY_ICON`).
    pub fn callback_msg(&self) -> u32 {
        self.callback_msg
    }

    /// Explicitly removes the tray icon via `Shell_NotifyIconW(NIM_DELETE)`. Idempotent.
    pub fn remove(&mut self) {
        if !self.added || self.hwnd == 0 {
            self.added = false;
            return;
        }
        let nid = build_delete_nid(self.hwnd, self.uid);
        // SAFETY: `nid` identifies the active `(hWnd, uID)` tray icon to remove.
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
        self.added = false;
    }

    fn add_to_shell(&mut self, tooltip: &str) -> Result<(), WinError> {
        let nid = build_add_nid(self.hwnd, self.uid, self.callback_msg, self.hicon, tooltip);

        // SAFETY: `nid` is properly initialized with valid `cbSize`, `hWnd`, `uID`, `hIcon`, `szTip`.
        if !unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool() {
            return Err(last_win_error("Shell_NotifyIconW(NIM_ADD)"));
        }
        self.added = true;
        Ok(())
    }
}

fn base_nid(hwnd: isize, uid: u32) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: HWND(hwnd as *mut c_void),
        uID: uid,
        ..Default::default()
    }
}

fn build_add_nid(
    hwnd: isize,
    uid: u32,
    callback_msg: u32,
    hicon: isize,
    tooltip: &str,
) -> NOTIFYICONDATAW {
    let mut nid = base_nid(hwnd, uid);
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = callback_msg;
    nid.hIcon = HICON(hicon as *mut c_void);
    write_utf16_fixed(&mut nid.szTip, tooltip);
    nid
}

fn build_tooltip_nid(hwnd: isize, uid: u32, tooltip: &str) -> NOTIFYICONDATAW {
    let mut nid = base_nid(hwnd, uid);
    nid.uFlags = NIF_TIP;
    write_utf16_fixed(&mut nid.szTip, tooltip);
    nid
}

fn build_balloon_nid(hwnd: isize, uid: u32, title: &str, msg: &str) -> NOTIFYICONDATAW {
    let mut nid = base_nid(hwnd, uid);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    write_utf16_fixed(&mut nid.szInfoTitle, title);
    write_utf16_fixed(&mut nid.szInfo, msg);
    nid
}

fn build_delete_nid(hwnd: isize, uid: u32) -> NOTIFYICONDATAW {
    base_nid(hwnd, uid)
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
        if self.owns_icon && self.hicon != 0 {
            // SAFETY: `self.hicon` was created via `CreateIconIndirect` and is owned by `self`.
            let _ = unsafe { DestroyIcon(HICON(self.hicon as *mut c_void)) };
            self.hicon = 0;
        }
    }
}

/// Shows the native Win32 context menu at screen coordinates `(x, y)` using
/// `CreatePopupMenu` + `TrackPopupMenu`, returning the selected [`TrayAction`]
/// (or `None` if cancelled).
///
/// Reused by both the tray icon right-click handler and `T14`'s main strip
/// right-click handler so the menu is never clipped by the 200 px strip height.
pub fn show_context_menu(hwnd: isize, x: i32, y: i32, state: &MenuState) -> Option<TrayAction> {
    if hwnd == 0 {
        return None;
    }

    let menu = match build_context_menu(state) {
        Ok(m) => m,
        Err(err) => {
            log::warn!("Failed to build Win32 context menu: {err}");
            return None;
        }
    };

    let owner = HWND(hwnd as *mut c_void);

    // Per Microsoft KB Q135788, the owning window must be brought to foreground before
    // `TrackPopupMenu` so clicking outside immediately dismisses the popup menu.
    // SAFETY: `owner` is a valid non-null HWND.
    unsafe {
        let _ = SetForegroundWindow(owner);
    }

    let flags = TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY;
    // SAFETY: `menu.handle()` is a valid popup menu, `owner` is a valid HWND, and
    // `TPM_RETURNCMD` causes `TrackPopupMenu` to return the selected command ID directly.
    let selected: BOOL = unsafe { TrackPopupMenu(menu.handle(), flags, x, y, None, owner, None) };

    // Per KB Q135788, post `WM_NULL` to force a task switch so subsequent tray clicks work.
    // SAFETY: `owner` is a valid non-null HWND.
    unsafe {
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
    }

    // `menu` is destroyed cleanly when `MenuGuard` drops here.
    let cmd_id = selected.0 as u32;
    if cmd_id == 0 {
        None
    } else {
        command_id_to_action(cmd_id)
    }
}

/// Convenience helper that queries the current cursor position in screen coordinates
/// and opens [`show_context_menu`] there (handy for tray right-click handlers).
pub fn show_context_menu_at_cursor(hwnd: isize, state: &MenuState) -> Option<TrayAction> {
    let mut pt = POINT::default();
    // SAFETY: `pt` is a valid mutable `POINT` pointer.
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return None;
    }
    show_context_menu(hwnd, pt.x, pt.y, state)
}

/// RAII owner for a Win32 `HMENU` (destroys the menu and all attached submenus on drop).
struct MenuGuard {
    hmenu: HMENU,
}

impl MenuGuard {
    fn new() -> Result<Self, WinError> {
        // SAFETY: `CreatePopupMenu` takes no arguments and returns an owned `HMENU`.
        let hmenu = unsafe { CreatePopupMenu() }.map_err(|err| WinError::Api {
            api: "CreatePopupMenu",
            code: err.code().0 as u32,
            message: err.message(),
        })?;
        Ok(Self { hmenu })
    }

    fn handle(&self) -> HMENU {
        self.hmenu
    }

    /// Transfers ownership of this `HMENU` into a parent menu via `MF_POPUP` so the
    /// parent's `DestroyMenu` will destroy it.
    fn into_raw(mut self) -> HMENU {
        let h = self.hmenu;
        self.hmenu = HMENU::default();
        h
    }
}

impl Drop for MenuGuard {
    fn drop(&mut self) {
        if !self.hmenu.is_invalid() {
            // SAFETY: `self.hmenu` is still owned by this guard and not attached to a parent.
            let _ = unsafe { DestroyMenu(self.hmenu) };
            self.hmenu = HMENU::default();
        }
    }
}

fn build_context_menu(state: &MenuState) -> Result<MenuGuard, WinError> {
    let root = MenuGuard::new()?;

    // 1. Show / Hide + Always-on-top pin (Window mode)
    append_item(
        root.handle(),
        CMD_TOGGLE_VISIBLE,
        "显示/隐藏",
        state.visible,
    )?;
    if state.window_mode == WindowMode::Window {
        append_item(
            root.handle(),
            CMD_TOGGLE_PIN,
            "窗口置顶",
            state.always_on_top,
        )?;
    }
    append_separator(root.handle())?;

    // 2. Theme submenu
    let cur_theme = normalize_theme_name(&state.theme_name);
    let theme_sub = MenuGuard::new()?;
    append_item(
        theme_sub.handle(),
        CMD_THEME_PI_LIGHT,
        "Pi 浅色（暖纸月长石）",
        cur_theme == "pi-light",
    )?;
    append_item(
        theme_sub.handle(),
        CMD_THEME_PI_DARK,
        "Pi 深色（深蓝灰石板）",
        cur_theme == "pi-dark",
    )?;
    append_item(
        theme_sub.handle(),
        CMD_THEME_PI_AUTO,
        "Pi 跟随 Windows 系统",
        cur_theme == "pi-auto",
    )?;
    append_separator(theme_sub.handle())?;
    append_item(
        theme_sub.handle(),
        CMD_THEME_STEEL,
        "工业深灰 (Steel)",
        cur_theme == "steel",
    )?;
    append_item(
        theme_sub.handle(),
        CMD_THEME_MONO_AMBER,
        "琥珀仪表 (Mono Amber)",
        cur_theme == "mono-amber",
    )?;
    append_item(
        theme_sub.handle(),
        CMD_THEME_HIGH_CONTRAST,
        "高对比度 (High Contrast)",
        cur_theme == "high-contrast",
    )?;
    append_submenu(root.handle(), theme_sub, "外观主题")?;

    // 3. Window mode submenu: Window / AppBar / Overlay
    let mode_sub = MenuGuard::new()?;
    append_item(
        mode_sub.handle(),
        CMD_MODE_WINDOW,
        "窗口模式（可缩放）",
        state.window_mode == WindowMode::Window,
    )?;
    append_item(
        mode_sub.handle(),
        CMD_MODE_APPBAR,
        "AppBar（顶部工作区吸附）",
        state.window_mode == WindowMode::AppBar,
    )?;
    append_item(
        mode_sub.handle(),
        CMD_MODE_OVERLAY,
        "Overlay（置顶穿透）",
        state.window_mode == WindowMode::Overlay,
    )?;
    append_submenu(root.handle(), mode_sub, "窗口模式")?;

    // 4. Strip layout preset submenu (for AppBar / Overlay modes)
    let preset_sub = MenuGuard::new()?;
    append_item(
        preset_sub.handle(),
        CMD_PRESET_FULL,
        "全量 (A)",
        state.preset == LayoutPreset::Full,
    )?;
    append_item(
        preset_sub.handle(),
        CMD_PRESET_MINIMAL,
        "极简 (B)",
        state.preset == LayoutPreset::Minimal,
    )?;
    append_item(
        preset_sub.handle(),
        CMD_PRESET_STREAM,
        "数字流 (C)",
        state.preset == LayoutPreset::Stream,
    )?;
    append_submenu(root.handle(), preset_sub, "吸附条布局")?;

    // 5. Autostart toggle
    append_item(
        root.handle(),
        CMD_TOGGLE_AUTOSTART,
        "开机自启",
        state.autostart_enabled,
    )?;
    append_separator(root.handle())?;

    // 6. Config & Info
    append_item(root.handle(), CMD_OPEN_CONFIG, "打开配置文件", false)?;
    append_item(root.handle(), CMD_RELOAD_CONFIG, "重载配置", false)?;
    append_item(root.handle(), CMD_ABOUT, "关于 VIGIL", false)?;
    append_separator(root.handle())?;

    // 7. Quit
    append_item(root.handle(), CMD_QUIT, "退出", false)?;

    Ok(root)
}

fn append_item(menu: HMENU, id: u32, label: &str, checked: bool) -> Result<(), WinError> {
    let wide = to_utf16_nul(label);
    let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
    // SAFETY: `menu` is a valid `HMENU` and `wide` is a NUL-terminated UTF-16 buffer.
    unsafe { AppendMenuW(menu, flags, id as usize, PCWSTR(wide.as_ptr())) }.map_err(|err| {
        WinError::Api {
            api: "AppendMenuW",
            code: err.code().0 as u32,
            message: err.message(),
        }
    })
}

fn append_submenu(parent: HMENU, sub: MenuGuard, label: &str) -> Result<(), WinError> {
    let wide = to_utf16_nul(label);
    let sub_handle = sub.handle();
    // SAFETY: `parent` and `sub_handle` are valid `HMENU` handles; `wide` is NUL-terminated UTF-16.
    unsafe {
        AppendMenuW(
            parent,
            MF_POPUP,
            sub_handle.0 as usize,
            PCWSTR(wide.as_ptr()),
        )
    }
    .map_err(|err| WinError::Api {
        api: "AppendMenuW(MF_POPUP)",
        code: err.code().0 as u32,
        message: err.message(),
    })?;
    // Ownership of `sub` now belongs to `parent`.
    let _ = sub.into_raw();
    Ok(())
}

fn append_separator(menu: HMENU) -> Result<(), WinError> {
    // SAFETY: `menu` is a valid `HMENU`.
    unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) }.map_err(|err| WinError::Api {
        api: "AppendMenuW(MF_SEPARATOR)",
        code: err.code().0 as u32,
        message: err.message(),
    })
}

fn to_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copies `text` as UTF-16 into a fixed-size Win32 buffer, always NUL-terminating
/// and never splitting UTF-16 surrogate pairs when truncating.
fn write_utf16_fixed<const N: usize>(buf: &mut [u16; N], text: &str) {
    buf.fill(0);
    if N <= 1 {
        return;
    }
    let max_units = N - 1;
    let mut pos = 0usize;
    let mut scratch = [0u16; 2];
    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut scratch);
        if pos + encoded.len() > max_units {
            break;
        }
        buf[pos..pos + encoded.len()].copy_from_slice(encoded);
        pos += encoded.len();
    }
    buf[pos] = 0;
}

fn preferred_tray_icon_size() -> i32 {
    // SAFETY: `GetSystemMetrics` with `SM_CXSMICON` is always safe.
    let metric = unsafe { GetSystemMetrics(SM_CXSMICON) };
    if metric >= 24 {
        32
    } else {
        16
    }
}

/// Loads the formal 16×16 / 32×32 `assets/icon.ico` embedded as Win32 resource ID `1`
/// by `build.rs`. Returns `None` in binaries without the icon resource (e.g. unit test
/// executables), allowing callers to fall back cleanly to [`create_fallback_icon`].
fn load_embedded_app_icon(size: i32) -> Option<HICON> {
    // SAFETY: `GetModuleHandleW(None)` retrieves the current process executable module handle.
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }.ok()?.into();
    // SAFETY: `MAKEINTRESOURCEW(APP_ICON_RESOURCE_ID)` is a standard integer resource ID;
    // `LR_DEFAULTCOLOR` without `LR_SHARED` returns an owned `HICON` destroyed via `DestroyIcon`.
    let handle = unsafe {
        LoadImageW(
            Some(hinstance),
            PCWSTR(APP_ICON_RESOURCE_ID as *const u16),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        )
    }
    .ok()?;
    if handle.is_invalid() {
        return None;
    }
    Some(HICON(handle.0))
}

/// Synthesizes a clean minimalist VIGIL fallback icon (16×16 or 32×32) using pure
/// Win32 GDI `CreateDIBSection` + `CreateIconIndirect` (zero external `.ico` file
/// required until `T17` ships formal icon resources).
fn create_fallback_icon(size: i32) -> Option<HICON> {
    let size = size.clamp(16, 64);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    // SAFETY: `bmi` is properly initialized; `CreateDIBSection` allocates a 32-bpp BGRA buffer.
    let color_bmp: HBITMAP =
        unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }.ok()?;
    if color_bmp.is_invalid() || bits_ptr.is_null() {
        return None;
    }

    let pixel_count = (size as usize) * (size as usize);
    // SAFETY: `bits_ptr` points to `size * size` BGRA `u32` pixels allocated by `CreateDIBSection`.
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr.cast::<u32>(), pixel_count) };
    render_fallback_icon_pixels(pixels, size as usize);

    // 1-bit monochrome AND mask (all zeros = opaque; per-pixel alpha comes from 32-bpp DIB).
    let mask_stride = ((size as usize).div_ceil(16)) * 2;
    let mask_bytes = vec![0u8; mask_stride * (size as usize)];
    // SAFETY: `mask_bytes` is sized for a `size x size` 1-bpp bitmap.
    let mask_bmp: HBITMAP =
        unsafe { CreateBitmap(size, size, 1, 1, Some(mask_bytes.as_ptr().cast())) };
    if mask_bmp.is_invalid() {
        // SAFETY: `color_bmp` is a valid GDI bitmap owned locally.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        }
        return None;
    }

    let icon_info = ICONINFO {
        fIcon: TRUE,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };

    // SAFETY: `icon_info` holds valid `hbmMask` and `hbmColor` bitmaps; `CreateIconIndirect`
    // copies them internally so both bitmaps are deleted immediately afterwards.
    let hicon = unsafe { CreateIconIndirect(&icon_info) }.ok();

    // SAFETY: Freeing temporary GDI bitmaps created above.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
    }

    hicon
}

/// Paints a sharp minimalist VIGIL status-strip glyph into a `size x size` BGRA buffer:
/// dark steel plate (`#0C0E11`), 1 px hairline frame (`#2B3036`), bright cyan top strip
/// (`#22D3EE`), and three vertical status bars underneath.
fn render_fallback_icon_pixels(pixels: &mut [u32], size: usize) {
    const BG: u32 = 0xFF0C_0E11; // ARGB: #0C0E11
    const BORDER: u32 = 0xFF2B_3036; // ARGB: #2B3036
    const CYAN: u32 = 0xFF22_D3EE; // ARGB: #22D3EE
    const TEXT_LIGHT: u32 = 0xFFE6_EDF3; // ARGB: #E6EDF3
    const AMBER: u32 = 0xFFF5_A524; // ARGB: #F5A524

    let strip_top = (size / 8).max(2);
    let strip_bottom = (size * 3 / 8).max(strip_top + 2);
    let pad = (size / 8).max(2);

    let bar_top = strip_bottom + (size / 8).max(2);
    let bar_bottom = size.saturating_sub(pad + 1);
    let inner_w = size.saturating_sub(pad * 2);

    for y in 0..size {
        for x in 0..size {
            let mut color = BG;

            if x == 0 || y == 0 || x + 1 == size || y + 1 == size {
                color = BORDER;
            } else if y >= strip_top && y < strip_bottom && x >= pad && x < size - pad {
                color = CYAN;
            } else if y >= bar_top && y < bar_bottom && x >= pad && x < size - pad && inner_w >= 6 {
                let rel_x = x - pad;
                let col_w = (inner_w / 3).max(2);
                let col_idx = rel_x / col_w;
                let in_col_x = rel_x % col_w;
                if in_col_x + 1 < col_w {
                    let bar_h = bar_bottom - bar_top;
                    let rel_y = y - bar_top;
                    match col_idx {
                        0 if rel_y >= bar_h / 3 => color = CYAN,
                        1 if rel_y >= bar_h / 6 => color = TEXT_LIGHT,
                        2 if rel_y >= bar_h / 2 => color = AMBER,
                        _ => {}
                    }
                }
            }

            pixels[y * size + x] = color;
        }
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
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetMenuItemCount, GetMenuState, GetSubMenu, MF_BYCOMMAND,
        MF_BYPOSITION, WINDOW_EX_STYLE, WS_POPUP,
    };

    #[test]
    fn command_id_round_trips_to_expected_tray_actions() {
        assert_eq!(
            command_id_to_action(CMD_TOGGLE_VISIBLE),
            Some(TrayAction::ToggleVisible)
        );
        assert_eq!(
            command_id_to_action(CMD_MODE_APPBAR),
            Some(TrayAction::SetWindowMode(WindowMode::AppBar))
        );
        assert_eq!(
            command_id_to_action(CMD_MODE_OVERLAY),
            Some(TrayAction::SetWindowMode(WindowMode::Overlay))
        );
        assert_eq!(
            command_id_to_action(CMD_PRESET_FULL),
            Some(TrayAction::SetPreset(LayoutPreset::Full))
        );
        assert_eq!(
            command_id_to_action(CMD_PRESET_MINIMAL),
            Some(TrayAction::SetPreset(LayoutPreset::Minimal))
        );
        assert_eq!(
            command_id_to_action(CMD_PRESET_STREAM),
            Some(TrayAction::SetPreset(LayoutPreset::Stream))
        );
        assert_eq!(
            command_id_to_action(CMD_TOGGLE_AUTOSTART),
            Some(TrayAction::ToggleAutostart)
        );
        assert_eq!(
            command_id_to_action(CMD_OPEN_CONFIG),
            Some(TrayAction::OpenConfig)
        );
        assert_eq!(
            command_id_to_action(CMD_RELOAD_CONFIG),
            Some(TrayAction::ReloadConfig)
        );
        assert_eq!(command_id_to_action(CMD_ABOUT), Some(TrayAction::About));
        assert_eq!(command_id_to_action(CMD_QUIT), Some(TrayAction::Quit));
        assert_eq!(command_id_to_action(0), None);
        assert_eq!(command_id_to_action(9999), None);
    }

    #[test]
    fn handle_tray_message_decodes_mouse_events() {
        assert_eq!(
            handle_tray_message(WM_TRAY_ICON, WM_RBUTTONUP as isize),
            Some(TrayNotification::ContextMenu)
        );
        assert_eq!(
            handle_tray_message(WM_TRAY_ICON, WM_CONTEXTMENU as isize),
            Some(TrayNotification::ContextMenu)
        );
        assert_eq!(
            handle_tray_message(WM_TRAY_ICON, WM_LBUTTONUP as isize),
            Some(TrayNotification::LeftClick)
        );
        assert_eq!(
            handle_tray_message(WM_TRAY_ICON, WM_LBUTTONDBLCLK as isize),
            Some(TrayNotification::LeftDoubleClick)
        );
        assert_eq!(handle_tray_message(0, WM_RBUTTONUP as isize), None);
    }

    #[test]
    fn write_utf16_fixed_truncates_and_nul_terminates() {
        let mut small = [0xFFFFu16; 6];
        write_utf16_fixed(&mut small, "VIGIL 状态条");
        assert_eq!(small[5], 0);
        let decoded = String::from_utf16_lossy(&small[..5]);
        assert_eq!(decoded, "VIGIL");
    }

    #[test]
    fn fallback_icon_creates_valid_16_and_32_px_hicons() {
        for size in [16, 32] {
            let hicon = create_fallback_icon(size).expect("fallback icon should be created");
            assert!(!hicon.is_invalid());
            // SAFETY: Cleaning up the test HICON we just created.
            unsafe {
                let _ = DestroyIcon(hicon);
            }
        }
    }

    #[test]
    fn bundled_ico_asset_contains_16_and_32_px_entries() {
        let ico_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("icon.ico");
        let bytes = std::fs::read(&ico_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", ico_path.display()));
        assert!(bytes.len() >= 6 + 32, "icon.ico too small");
        // ICONDIR: reserved=0, type=1 (ICO), count>=2
        assert_eq!(u16::from_le_bytes([bytes[0], bytes[1]]), 0);
        assert_eq!(u16::from_le_bytes([bytes[2], bytes[3]]), 1);
        let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        assert!(count >= 2, "expected at least 2 icon sizes, found {count}");

        let mut sizes = Vec::new();
        for idx in 0..count {
            let off = 6 + idx * 16;
            let w = bytes[off];
            let h = bytes[off + 1];
            sizes.push((w, h));
        }
        assert!(
            sizes.contains(&(16, 16)),
            "missing 16x16 entry in {sizes:?}"
        );
        assert!(
            sizes.contains(&(32, 32)),
            "missing 32x32 entry in {sizes:?}"
        );
    }

    #[test]
    fn context_menu_builds_all_items_and_reflects_checked_state() {
        let state = MenuState {
            visible: true,
            window_mode: WindowMode::Overlay,
            preset: LayoutPreset::Stream,
            theme_name: "pi-dark".to_string(),
            always_on_top: false,
            autostart_enabled: true,
        };
        let menu = build_context_menu(&state).expect("build_context_menu should succeed");
        let root = menu.handle();

        // Expected root items (Overlay mode — no "窗口置顶" item):
        // 0: 显示/隐藏, 1: sep, 2: 外观主题 (submenu), 3: 窗口模式 (submenu),
        // 4: 吸附条布局 (submenu), 5: 开机自启, 6: sep, 7: 打开配置文件, 8: 重载配置, 9: 关于, 10: sep, 11: 退出
        // SAFETY: `root` is a valid HMENU created by `build_context_menu`.
        let root_count = unsafe { GetMenuItemCount(Some(root)) };
        assert_eq!(root_count, 12);

        // SAFETY: Querying state flags on valid menu items.
        unsafe {
            assert_ne!(
                GetMenuState(root, CMD_TOGGLE_VISIBLE, MF_BYCOMMAND) & MF_CHECKED.0,
                0
            );
            assert_ne!(
                GetMenuState(root, CMD_TOGGLE_AUTOSTART, MF_BYCOMMAND) & MF_CHECKED.0,
                0
            );

            // Submenu at position 2: 外观主题
            let theme_sub = GetSubMenu(root, 2);
            assert!(!theme_sub.is_invalid());
            assert_eq!(GetMenuItemCount(Some(theme_sub)), 7);
            assert_ne!(
                GetMenuState(theme_sub, CMD_THEME_PI_DARK, MF_BYCOMMAND) & MF_CHECKED.0,
                0
            );

            // Submenu at position 3: 窗口模式
            let mode_sub = GetSubMenu(root, 3);
            assert!(!mode_sub.is_invalid());
            assert_eq!(GetMenuItemCount(Some(mode_sub)), 3);
            assert_eq!(
                GetMenuState(mode_sub, CMD_MODE_APPBAR, MF_BYCOMMAND) & MF_CHECKED.0,
                0
            );
            assert_ne!(
                GetMenuState(mode_sub, CMD_MODE_OVERLAY, MF_BYCOMMAND) & MF_CHECKED.0,
                0
            );

            // Submenu at position 4: 吸附条布局
            let preset_sub = GetSubMenu(root, 4);
            assert!(!preset_sub.is_invalid());
            assert_eq!(GetMenuItemCount(Some(preset_sub)), 3);
            assert_eq!(
                GetMenuState(preset_sub, CMD_PRESET_FULL, MF_BYCOMMAND) & MF_CHECKED.0,
                0
            );
            assert_eq!(
                GetMenuState(preset_sub, CMD_PRESET_MINIMAL, MF_BYCOMMAND) & MF_CHECKED.0,
                0
            );
            assert_ne!(
                GetMenuState(preset_sub, CMD_PRESET_STREAM, MF_BYCOMMAND) & MF_CHECKED.0,
                0
            );

            // Confirm position 2 is a popup submenu flag
            assert_ne!(GetMenuState(root, 2, MF_BYPOSITION) & MF_POPUP.0, 0);
        }
    }

    #[test]
    fn notify_icon_data_builders_populate_expected_fields() {
        let add = build_add_nid(0x1234, 7, WM_TRAY_ICON, 0x5678, "VIGIL 状态条");
        assert_eq!(add.cbSize as usize, size_of::<NOTIFYICONDATAW>());
        assert_eq!(add.hWnd.0 as isize, 0x1234);
        assert_eq!(add.uID, 7);
        assert_eq!(add.uFlags, NIF_MESSAGE | NIF_ICON | NIF_TIP);
        assert_eq!(add.uCallbackMessage, WM_TRAY_ICON);
        assert_eq!(add.hIcon.0 as isize, 0x5678);
        let tip_len = add.szTip.iter().position(|&c| c == 0).unwrap();
        assert_eq!(
            String::from_utf16_lossy(&add.szTip[..tip_len]),
            "VIGIL 状态条"
        );

        let balloon = build_balloon_nid(0x1234, 7, "热键冲突", "Ctrl+Alt+D 已被占用");
        assert_eq!(balloon.uFlags, NIF_INFO);
        assert_eq!(balloon.dwInfoFlags, NIIF_INFO);
        let title_len = balloon.szInfoTitle.iter().position(|&c| c == 0).unwrap();
        let info_len = balloon.szInfo.iter().position(|&c| c == 0).unwrap();
        assert_eq!(
            String::from_utf16_lossy(&balloon.szInfoTitle[..title_len]),
            "热键冲突"
        );
        assert_eq!(
            String::from_utf16_lossy(&balloon.szInfo[..info_len]),
            "Ctrl+Alt+D 已被占用"
        );

        let del = build_delete_nid(0x1234, 7);
        assert_eq!(del.cbSize as usize, size_of::<NOTIFYICONDATAW>());
        assert_eq!(del.hWnd.0 as isize, 0x1234);
        assert_eq!(del.uID, 7);
    }

    #[test]
    fn tray_icon_nim_add_modify_and_drop_nim_delete_smoke_test() {
        use windows::Win32::UI::WindowsAndMessaging::FindWindowW;

        // SAFETY: Standard Win32 CreateWindowExW on built-in "STATIC" class.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("vigil_tray_test"),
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
        .expect("CreateWindowExW for tray smoke test");

        // Check whether an interactive Explorer taskbar (`Shell_TrayWnd`) exists on the
        // current Win32 desktop. In headless/sandboxed test desktops where `Shell_TrayWnd`
        // is absent, `Shell_NotifyIconW(NIM_ADD)` returns `E_FAIL` and must fail cleanly
        // without panicking or leaking GDI/HICON handles.
        // SAFETY: Static wide string passed to `FindWindowW`.
        let has_shell_tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }
            .map(|h| !h.is_invalid())
            .unwrap_or(false);

        // Use a dedicated test UID so we never collide with a running VIGIL instance.
        match TrayIcon::with_id(hwnd.0 as isize, 0x7713, "VIGIL Test Tray") {
            Ok(mut tray) => {
                assert!(tray.is_added());
                tray.set_tooltip("VIGIL Test Updated")
                    .expect("TrayIcon NIM_MODIFY tooltip should succeed");
                tray.remove();
                assert!(!tray.is_added());
                // Idempotent second remove + Drop.
                tray.remove();
                drop(tray);
            }
            Err(err) => {
                assert!(
                    !has_shell_tray,
                    "Shell_TrayWnd is present on this desktop, so TrayIcon NIM_ADD should have succeeded, got: {err}"
                );
            }
        }

        // SAFETY: Destroying the temporary test window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn show_context_menu_null_hwnd_returns_none() {
        assert_eq!(show_context_menu(0, 0, 0, &MenuState::default()), None);
    }

    #[test]
    #[ignore = "interactive: briefly pops a live Win32 TrackPopupMenu and dismisses it via WM_CANCELMODE"]
    fn live_track_popup_menu_can_open_and_dismiss_cleanly() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::Duration;
        use windows::Win32::UI::WindowsAndMessaging::WM_CANCELMODE;

        // SAFETY: Standard Win32 CreateWindowExW on built-in "STATIC" class.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("vigil_menu_test"),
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
        .expect("CreateWindowExW for menu test");

        let raw_hwnd = hwnd.0 as isize;
        let done = Arc::new(AtomicBool::new(false));
        let done_bg = Arc::clone(&done);
        let cancel_thread = std::thread::spawn(move || {
            let target = HWND(raw_hwnd as *mut c_void);
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(25));
                if done_bg.load(Ordering::Relaxed) {
                    break;
                }
                // SAFETY: Posting `WM_CANCELMODE` to dismiss the modal popup menu loop.
                let _ = unsafe { PostMessageW(Some(target), WM_CANCELMODE, WPARAM(0), LPARAM(0)) };
            }
        });

        let action = show_context_menu(raw_hwnd, 0, 0, &MenuState::default());
        done.store(true, Ordering::Relaxed);
        let _ = cancel_thread.join();
        assert_eq!(action, None);

        // SAFETY: Destroying the temporary test window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}
