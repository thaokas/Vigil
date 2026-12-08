use std::ffi::c_void;

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

use crate::platform::WinError;

/// Per-user session named mutex (uses `Local\` rather than `Global\` so non-admin users and
/// multi-session setups never conflict or fail with access denied).
pub const MUTEX_NAME: &str = r"Local\VigilStrip";

/// RAII guard for the single-instance Windows mutex (`Local\VigilStrip`).
///
/// The underlying mutex handle is released via `CloseHandle` on drop.
#[derive(Debug)]
pub struct SingleInstance {
    handle: isize,
}

impl SingleInstance {
    /// Returns the raw Win32 mutex handle.
    pub fn raw_handle(&self) -> isize {
        self.handle
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        if self.handle != 0 {
            // SAFETY: `self.handle` was created by `CreateMutexW` and is still owned by `self`.
            let _ = unsafe { CloseHandle(HANDLE(self.handle as *mut c_void)) };
            self.handle = 0;
        }
    }
}

/// Attempts to acquire the per-user single-instance mutex (`Local\VigilStrip`).
///
/// - Returns `Ok(Some(guard))` if this process is the first instance in the current user session.
/// - Returns `Ok(None)` if another instance already holds the mutex (`ERROR_ALREADY_EXISTS`),
///   closing the duplicate handle cleanly so the caller can exit gracefully without prompting.
pub fn acquire() -> Result<Option<SingleInstance>, WinError> {
    // SAFETY: `w!("Local\\VigilStrip")` is a valid static NUL-terminated UTF-16 string and
    // passing `None` for security attributes uses the default process token ACL.
    let handle = unsafe { CreateMutexW(None, false, w!("Local\\VigilStrip")) }.map_err(|err| {
        WinError::Api {
            api: "CreateMutexW",
            code: err.code().0 as u32,
            message: err.message(),
        }
    })?;

    // SAFETY: `GetLastError` immediately inspects the thread-local error set by `CreateMutexW`.
    let last_err = unsafe { GetLastError() };
    if last_err == ERROR_ALREADY_EXISTS {
        // Close the duplicate handle to the existing mutex before returning.
        // SAFETY: `handle` is valid and owned by this call.
        let _ = unsafe { CloseHandle(handle) };
        return Ok(None);
    }

    Ok(Some(SingleInstance {
        handle: handle.0 as isize,
    }))
}
