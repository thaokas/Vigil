use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::fmt;
use std::path::PathBuf;

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::config::NvmlPolicy;
use crate::metrics::NvmlStatus;

/// Utilization threshold (%) above which an NVIDIA GPU is considered active under
/// [`NvmlPolicy::OnActive`]. At or below this value, NVML is not queried so a sleeping
/// dGPU stays in D3cold.
pub const NVML_ACTIVE_THRESHOLD_PCT: f32 = 0.5;

type NvmlReturn = u32;
type NvmlDevice = *mut c_void;

const NVML_SUCCESS: NvmlReturn = 0;
const NVML_TEMPERATURE_GPU: u32 = 0;
const NVML_DEVICE_NAME_BUFFER_SIZE: usize = 96;

/// Mirrors `nvmlMemory_t` from NVIDIA NVML C headers.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NvmlMemory {
    pub total: u64,
    pub free: u64,
    pub used: u64,
}

/// Result of a single NVML poll for an NVIDIA adapter.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NvmlReading {
    pub status: NvmlStatus,
    pub memory: Option<NvmlMemory>,
}

/// Pluggable NVML query backend (production uses [`DynamicNvmlBackend`]; tests may inject mocks).
pub trait NvmlBackend: Send {
    fn query(&mut self, adapter_name: &str) -> NvmlReading;
}

type FnNvmlInitV2 = unsafe extern "C" fn() -> NvmlReturn;
type FnNvmlShutdown = unsafe extern "C" fn() -> NvmlReturn;
type FnNvmlDeviceGetCountV2 = unsafe extern "C" fn(device_count: *mut u32) -> NvmlReturn;
type FnNvmlDeviceGetHandleByIndexV2 =
    unsafe extern "C" fn(index: u32, device: *mut NvmlDevice) -> NvmlReturn;
type FnNvmlDeviceGetName =
    unsafe extern "C" fn(device: NvmlDevice, name: *mut c_char, length: u32) -> NvmlReturn;
type FnNvmlDeviceGetTemperature =
    unsafe extern "C" fn(device: NvmlDevice, sensor_type: u32, temp: *mut u32) -> NvmlReturn;
type FnNvmlDeviceGetPowerUsage =
    unsafe extern "C" fn(device: NvmlDevice, power_mw: *mut u32) -> NvmlReturn;
type FnNvmlDeviceGetMemoryInfo =
    unsafe extern "C" fn(device: NvmlDevice, memory: *mut NvmlMemory) -> NvmlReturn;

struct NvmlLibrary {
    module: HMODULE,
    initialized: bool,
    fn_shutdown: FnNvmlShutdown,
    fn_device_get_count_v2: FnNvmlDeviceGetCountV2,
    fn_device_get_handle_by_index_v2: FnNvmlDeviceGetHandleByIndexV2,
    fn_device_get_name: FnNvmlDeviceGetName,
    fn_device_get_temperature: FnNvmlDeviceGetTemperature,
    fn_device_get_power_usage: FnNvmlDeviceGetPowerUsage,
    fn_device_get_memory_info: FnNvmlDeviceGetMemoryInfo,
}

// SAFETY: NVML handles and DLL module handles are process-wide and thread-safe per NVML docs;
// exclusive ownership (`Send`) can be moved to the sampler thread.
unsafe impl Send for NvmlLibrary {}

impl Drop for NvmlLibrary {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: `nvmlInit_v2` succeeded during load and `self` owns the library lifecycle.
            unsafe {
                let _ = (self.fn_shutdown)();
            }
            self.initialized = false;
        }
        if !self.module.is_invalid() {
            // SAFETY: `self.module` was returned by `LoadLibraryW` and is owned by `self`.
            unsafe {
                let _ = FreeLibrary(self.module);
            }
            self.module = HMODULE::default();
        }
    }
}

/// RAII guard used only during library initialization so partial loads never leak `HMODULE`.
struct ModuleGuard(HMODULE);

impl ModuleGuard {
    fn into_raw(mut self) -> HMODULE {
        let m = self.0;
        self.0 = HMODULE::default();
        m
    }
}

impl Drop for ModuleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was loaded by `LoadLibraryW` and not yet transferred to `NvmlLibrary`.
            unsafe {
                let _ = FreeLibrary(self.0);
            }
            self.0 = HMODULE::default();
        }
    }
}

/// Resolves a NUL-terminated ANSI export name from `module`.
///
/// # Safety
/// Caller must ensure `T` is a function pointer type matching the exact C ABI signature of `symbol`.
unsafe fn resolve_symbol<T: Copy>(module: HMODULE, symbol: &[u8]) -> Option<T> {
    debug_assert!(symbol.ends_with(b"\0"));
    // SAFETY: `module` is a valid loaded DLL handle and `symbol` is NUL-terminated.
    let proc_addr = unsafe { GetProcAddress(module, PCSTR::from_raw(symbol.as_ptr())) }?;
    // SAFETY: Caller guarantees `T` matches the exported function pointer signature; both are pointer-sized.
    let typed: T = unsafe { std::mem::transmute_copy(&proc_addr) };
    Some(typed)
}

fn load_module_wide(path: &str) -> Option<HMODULE> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
    unsafe { LoadLibraryW(PCWSTR::from_raw(wide.as_ptr())) }.ok()
}

fn load_nvml_module() -> Option<HMODULE> {
    if let Some(module) = load_module_wide("nvml.dll") {
        return Some(module);
    }
    // Fallback for legacy non-DCH NVIDIA drivers where nvml.dll resides under NVSMI.
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let mut fallback = PathBuf::from(pf);
        fallback.push("NVIDIA Corporation");
        fallback.push("NVSMI");
        fallback.push("nvml.dll");
        if let Some(path_str) = fallback.to_str() {
            return load_module_wide(path_str);
        }
    }
    None
}

impl NvmlLibrary {
    fn load() -> Option<Self> {
        let guard = ModuleGuard(load_nvml_module()?);
        let module = guard.0;

        // SAFETY: Each symbol signature matches the official NVIDIA `nvml.h` C ABI.
        let fn_init_v2: FnNvmlInitV2 = unsafe { resolve_symbol(module, b"nvmlInit_v2\0") }?;
        let fn_shutdown: FnNvmlShutdown = unsafe { resolve_symbol(module, b"nvmlShutdown\0") }?;
        let fn_device_get_count_v2: FnNvmlDeviceGetCountV2 =
            unsafe { resolve_symbol(module, b"nvmlDeviceGetCount_v2\0") }?;
        let fn_device_get_handle_by_index_v2: FnNvmlDeviceGetHandleByIndexV2 =
            unsafe { resolve_symbol(module, b"nvmlDeviceGetHandleByIndex_v2\0") }?;
        let fn_device_get_name: FnNvmlDeviceGetName =
            unsafe { resolve_symbol(module, b"nvmlDeviceGetName\0") }?;
        let fn_device_get_temperature: FnNvmlDeviceGetTemperature =
            unsafe { resolve_symbol(module, b"nvmlDeviceGetTemperature\0") }?;
        let fn_device_get_power_usage: FnNvmlDeviceGetPowerUsage =
            unsafe { resolve_symbol(module, b"nvmlDeviceGetPowerUsage\0") }?;
        let fn_device_get_memory_info: FnNvmlDeviceGetMemoryInfo =
            unsafe { resolve_symbol(module, b"nvmlDeviceGetMemoryInfo\0") }?;

        // SAFETY: `fn_init_v2` was resolved from `nvml.dll` with matching C signature.
        let init_rc = unsafe { fn_init_v2() };
        if init_rc != NVML_SUCCESS {
            log::info!("nvmlInit_v2 failed with code {init_rc}; NVML unavailable");
            return None;
        }

        Some(Self {
            module: guard.into_raw(),
            initialized: true,
            fn_shutdown,
            fn_device_get_count_v2,
            fn_device_get_handle_by_index_v2,
            fn_device_get_name,
            fn_device_get_temperature,
            fn_device_get_power_usage,
            fn_device_get_memory_info,
        })
    }

    fn query_adapter(&self, adapter_name: &str) -> NvmlReading {
        let mut count: u32 = 0;
        // SAFETY: NVML is initialized and `count` is a valid out pointer.
        let rc = unsafe { (self.fn_device_get_count_v2)(&mut count) };
        if rc != NVML_SUCCESS || count == 0 {
            return NvmlReading::default();
        }

        let target = select_nvml_device(self, count, adapter_name);
        let Some(device) = target else {
            return NvmlReading::default();
        };

        let mut temp_c: u32 = 0;
        // SAFETY: `device` is a valid handle obtained from `nvmlDeviceGetHandleByIndex_v2`.
        let temp_ok =
            unsafe { (self.fn_device_get_temperature)(device, NVML_TEMPERATURE_GPU, &mut temp_c) }
                == NVML_SUCCESS;

        let mut power_mw: u32 = 0;
        // SAFETY: `device` is a valid handle and `power_mw` is a valid out pointer.
        let power_ok =
            unsafe { (self.fn_device_get_power_usage)(device, &mut power_mw) } == NVML_SUCCESS;

        let mut mem = NvmlMemory::default();
        // SAFETY: `device` is a valid handle and `mem` matches `nvmlMemory_t`.
        let memory =
            if unsafe { (self.fn_device_get_memory_info)(device, &mut mem) } == NVML_SUCCESS {
                Some(mem)
            } else {
                None
            };

        let status = if temp_ok || power_ok {
            NvmlStatus::Active {
                temp_c: if temp_ok { temp_c } else { 0 },
                power_w: if power_ok {
                    power_mw as f32 / 1000.0
                } else {
                    0.0
                },
            }
        } else {
            NvmlStatus::Unavailable
        };

        NvmlReading { status, memory }
    }
}

fn select_nvml_device(lib: &NvmlLibrary, count: u32, adapter_name: &str) -> Option<NvmlDevice> {
    let want_norm = adapter_name.trim().to_ascii_lowercase();
    let mut fallback: Option<NvmlDevice> = None;

    for idx in 0..count {
        let mut device: NvmlDevice = std::ptr::null_mut();
        // SAFETY: `idx < count` and `device` is a valid out pointer.
        let rc = unsafe { (lib.fn_device_get_handle_by_index_v2)(idx, &mut device) };
        if rc != NVML_SUCCESS || device.is_null() {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(device);
        }

        let mut name_buf = [0u8; NVML_DEVICE_NAME_BUFFER_SIZE];
        // SAFETY: `device` is valid and `name_buf` has `NVML_DEVICE_NAME_BUFFER_SIZE` writable bytes.
        let name_rc = unsafe {
            (lib.fn_device_get_name)(
                device,
                name_buf.as_mut_ptr().cast::<c_char>(),
                name_buf.len() as u32,
            )
        };
        if count == 1 {
            return Some(device);
        }
        if name_rc == NVML_SUCCESS {
            // Ensure NUL termination even if driver filled the entire buffer.
            name_buf[NVML_DEVICE_NAME_BUFFER_SIZE - 1] = 0;
            // SAFETY: `name_buf` is guaranteed to contain a NUL terminator.
            let cstr = unsafe { CStr::from_ptr(name_buf.as_ptr().cast::<c_char>()) };
            let got_norm = cstr.to_string_lossy().trim().to_ascii_lowercase();
            if !want_norm.is_empty()
                && (got_norm == want_norm
                    || got_norm.contains(&want_norm)
                    || want_norm.contains(&got_norm))
            {
                return Some(device);
            }
        }
    }

    fallback
}

enum NvmlInitState {
    /// Never loaded yet (keeps sleeping dGPU in D3cold until an active query is needed).
    Uninitialized,
    Loaded(NvmlLibrary),
    /// Previous load or `nvmlInit_v2` failed; latched to avoid repeated DLL probes.
    Failed,
}

/// Lazy dynamic `nvml.dll` loader. Does **not** touch `nvml.dll` until the first actual query.
pub struct DynamicNvmlBackend {
    state: NvmlInitState,
}

impl DynamicNvmlBackend {
    pub fn new() -> Self {
        Self {
            state: NvmlInitState::Uninitialized,
        }
    }
}

impl Default for DynamicNvmlBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NvmlBackend for DynamicNvmlBackend {
    fn query(&mut self, adapter_name: &str) -> NvmlReading {
        if matches!(self.state, NvmlInitState::Uninitialized) {
            match NvmlLibrary::load() {
                Some(lib) => {
                    log::info!("NVML dynamically loaded and initialized");
                    self.state = NvmlInitState::Loaded(lib);
                }
                None => {
                    log::info!("nvml.dll unavailable; GPU temperature/power disabled");
                    self.state = NvmlInitState::Failed;
                }
            }
        }

        match &self.state {
            NvmlInitState::Loaded(lib) => lib.query_adapter(adapter_name),
            NvmlInitState::Uninitialized | NvmlInitState::Failed => NvmlReading::default(),
        }
    }
}

/// Policy-enforcing bridge around NVML that prevents waking a sleeping NVIDIA dGPU.
pub struct NvmlBridge {
    backend: Box<dyn NvmlBackend>,
    cached: HashMap<u64, NvmlReading>,
}

impl fmt::Debug for NvmlBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NvmlBridge")
            .field("cached_count", &self.cached.len())
            .finish()
    }
}

impl Default for NvmlBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl NvmlBridge {
    /// Creates a bridge backed by lazy dynamic `LoadLibraryW("nvml.dll")`.
    /// Does **not** load `nvml.dll` or call `nvmlInit_v2` during construction.
    pub fn new() -> Self {
        Self::with_backend(Box::new(DynamicNvmlBackend::new()))
    }

    /// Creates a bridge with a custom [`NvmlBackend`] (for deterministic contract tests).
    pub fn with_backend(backend: Box<dyn NvmlBackend>) -> Self {
        Self {
            backend,
            cached: HashMap::new(),
        }
    }

    /// Evaluates the anti-wake [`NvmlPolicy`] for an NVIDIA adapter and queries NVML only when
    /// permitted and `slow_tick` is `true`.
    ///
    /// - [`NvmlPolicy::Off`]: never calls NVML, returns [`NvmlStatus::Unavailable`].
    /// - [`NvmlPolicy::OnActive`]: if `util_max_pct <= 0.5`, never calls NVML and returns
    ///   [`NvmlStatus::Sleeping`]; if `util_max_pct > 0.5`, queries NVML on `slow_tick` and
    ///   reuses the cached active reading on fast ticks.
    /// - [`NvmlPolicy::Always`]: queries NVML on every `slow_tick` and reuses the cached active
    ///   reading on fast ticks.
    pub fn poll(
        &mut self,
        luid: u64,
        adapter_name: &str,
        util_max_pct: f32,
        policy: NvmlPolicy,
        slow_tick: bool,
    ) -> NvmlReading {
        match policy {
            NvmlPolicy::Off => {
                self.cached.remove(&luid);
                NvmlReading {
                    status: NvmlStatus::Unavailable,
                    memory: None,
                }
            }
            NvmlPolicy::OnActive => {
                if util_max_pct.is_nan() || util_max_pct <= NVML_ACTIVE_THRESHOLD_PCT {
                    self.cached.remove(&luid);
                    return NvmlReading {
                        status: NvmlStatus::Sleeping,
                        memory: None,
                    };
                }
                self.query_or_cached(luid, adapter_name, slow_tick)
            }
            NvmlPolicy::Always => self.query_or_cached(luid, adapter_name, slow_tick),
        }
    }

    fn query_or_cached(&mut self, luid: u64, adapter_name: &str, slow_tick: bool) -> NvmlReading {
        if slow_tick {
            let reading = self.backend.query(adapter_name);
            self.cached.insert(luid, reading);
            reading
        } else {
            self.cached
                .get(&luid)
                .copied()
                .filter(|r| matches!(r.status, NvmlStatus::Active { .. }))
                .unwrap_or_default()
        }
    }
}
