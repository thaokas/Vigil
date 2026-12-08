use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};

use crate::platform::WinError;

const RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE_NAME: PCWSTR = w!("Vigil");

/// RAII wrapper guaranteeing `RegCloseKey` is invoked on all exit paths.
struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an open registry key handle owned by this guard.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

/// Formats an executable path into a double-quoted Windows `Run` registry value
/// (`"\"C:\\...\\vigil.exe\""`) so paths containing spaces launch reliably.
pub fn format_run_value(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        raw.into_owned()
    } else {
        format!("\"{raw}\"")
    }
}

/// Returns `true` if `"Vigil"` is currently registered under
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn is_enabled() -> bool {
    let mut hkey = HKEY::default();
    // SAFETY: Valid predefined root `HKEY_CURRENT_USER`, static subkey string, and out pointer.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            None,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }
    let _guard = RegKeyGuard(hkey);

    let mut value_type = REG_VALUE_TYPE::default();
    let mut data_bytes: u32 = 0;
    // SAFETY: `hkey` is open for `KEY_QUERY_VALUE`; querying size only (`lpdata = None`).
    let q_status = unsafe {
        RegQueryValueExW(
            hkey,
            VALUE_NAME,
            None,
            Some(&mut value_type),
            None,
            Some(&mut data_bytes),
        )
    };

    q_status == ERROR_SUCCESS
        && (value_type == REG_SZ || value_type == REG_EXPAND_SZ)
        && data_bytes > 2
}

/// Installs per-user autostart under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
/// (`"Vigil" = "\"<exe_path>\""`) without requiring administrator privileges.
pub fn install(exe_path: &Path) -> Result<(), WinError> {
    let formatted = format_run_value(exe_path);
    let utf16_bytes: Vec<u8> = formatted
        .encode_utf16()
        .chain(std::iter::once(0u16))
        .flat_map(u16::to_le_bytes)
        .collect();

    let mut hkey = HKEY::default();
    // SAFETY: Valid HKCU root, static subkey string, and initialized out pointer.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(reg_error("RegCreateKeyExW", status));
    }
    let _guard = RegKeyGuard(hkey);

    // SAFETY: `hkey` is open for `KEY_SET_VALUE`; `utf16_bytes` is a NUL-terminated UTF-16LE buffer.
    let set_status = unsafe { RegSetValueExW(hkey, VALUE_NAME, None, REG_SZ, Some(&utf16_bytes)) };
    if set_status != ERROR_SUCCESS {
        return Err(reg_error("RegSetValueExW", set_status));
    }

    Ok(())
}

/// Removes the `"Vigil"` autostart entry from `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
///
/// Idempotent: returns `Ok(())` if the key or value does not exist.
pub fn uninstall() -> Result<(), WinError> {
    let mut hkey = HKEY::default();
    // SAFETY: Valid HKCU root, static subkey string, and out pointer.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            None,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if status != ERROR_SUCCESS {
        return Err(reg_error("RegOpenKeyExW", status));
    }
    let _guard = RegKeyGuard(hkey);

    // SAFETY: `hkey` is open for `KEY_SET_VALUE` and `VALUE_NAME` is a valid static PCWSTR.
    let del_status = unsafe { RegDeleteValueW(hkey, VALUE_NAME) };
    if del_status == ERROR_SUCCESS || del_status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }

    Err(reg_error("RegDeleteValueW", del_status))
}

fn reg_error(api: &'static str, err: WIN32_ERROR) -> WinError {
    WinError::Api {
        api,
        code: err.0,
        message: err.to_hresult().message(),
    }
}
