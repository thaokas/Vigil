use std::fmt;
use std::mem::{size_of, MaybeUninit};

use thiserror::Error;
use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_CALC_NEGATIVE_DENOMINATOR,
    PDH_CALC_NEGATIVE_TIMEBASE, PDH_CALC_NEGATIVE_VALUE, PDH_CSTATUS_INVALID_DATA,
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_NO_INSTANCE, PDH_CSTATUS_VALID_DATA, PDH_FMT,
    PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
    PDH_INVALID_DATA, PDH_MORE_DATA, PDH_NO_DATA,
};

/// Win32 `PDH_FMT_NOCAP100` (`0x0000_8000`): do not cap percentage counters at 100.0
/// (required for `% Processor Performance` and `% Processor Utility` under turbo boost).
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const PDH_FMT_DOUBLE_NOCAP: PDH_FMT = PDH_FMT(PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100);

/// Maximum number of retries when `PdhGetFormattedCounterArrayW` returns `PDH_MORE_DATA`
/// on the second call due to concurrent instance growth.
const WILDCARD_MAX_RETRIES: usize = 2;

#[derive(Debug, Error)]
pub enum PdhError {
    #[error("PdhOpenQueryW failed with status 0x{status:08X}")]
    OpenQuery { status: u32 },
    #[error("PdhAddEnglishCounterW failed for '{path}' with status 0x{status:08X}")]
    AddCounter { path: String, status: u32 },
    #[error("PdhCollectQueryData failed with status 0x{status:08X}")]
    Collect { status: u32 },
    #[error("PdhGetFormattedCounterValue failed with status 0x{status:08X}")]
    GetValue { status: u32 },
    #[error("PdhGetFormattedCounterArrayW failed with status 0x{status:08X}")]
    GetWildcardArray { status: u32 },
    #[error("PDH counter path contains interior NUL byte: '{path}'")]
    InvalidPath { path: String },
}

impl PdhError {
    /// Returns the underlying Win32/PDH status code when available.
    pub fn status(&self) -> Option<u32> {
        match *self {
            Self::OpenQuery { status }
            | Self::AddCounter { status, .. }
            | Self::Collect { status }
            | Self::GetValue { status }
            | Self::GetWildcardArray { status } => Some(status),
            Self::InvalidPath { .. } => None,
        }
    }
}

/// Opaque handle to a PDH counter registered on a [`PdhQuery`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CounterHandle(pub isize);

impl CounterHandle {
    #[inline]
    fn from_raw(raw: PDH_HCOUNTER) -> Self {
        Self(raw.0 as isize)
    }

    #[inline]
    fn as_raw(self) -> PDH_HCOUNTER {
        PDH_HCOUNTER(self.0 as *mut core::ffi::c_void)
    }
}

/// Single formatted instance entry returned by [`PdhQuery::get_wildcard_array`].
#[derive(Clone, Debug)]
pub struct WildcardItem {
    pub instance_name: String,
    pub value: f64,
}

/// Parsed identity of a `\GPU Engine(*)` PDH instance.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GpuEngineKey {
    pub pid: u32,
    pub luid: u64,
    pub phys: u32,
    pub eng: u32,
    pub eng_type: String,
}

/// RAII wrapper around a Windows PDH `HQUERY`.
///
/// Closes the underlying query (and all registered counters) on [`Drop`].
pub struct PdhQuery {
    query: PDH_HQUERY,
}

// SAFETY: A PDH `HQUERY` is a process-wide handle, not thread-affine.
// Exclusive ownership (`Send`) can safely be transferred to the sampler thread;
// `PdhQuery` remains `!Sync` because concurrent operations on one query are unsynchronized.
unsafe impl Send for PdhQuery {}

impl fmt::Debug for PdhQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PdhQuery")
            .field("query", &self.query)
            .finish()
    }
}

impl Drop for PdhQuery {
    fn drop(&mut self) {
        if !self.query.is_invalid() {
            // SAFETY: `self.query` is a valid handle opened by `PdhOpenQueryW` and exclusively owned by `self`.
            unsafe {
                let _ = PdhCloseQuery(self.query);
            }
            self.query = PDH_HQUERY::default();
        }
    }
}

impl PdhQuery {
    /// Opens a real-time PDH query.
    pub fn new() -> Result<Self, PdhError> {
        let mut query = PDH_HQUERY::default();
        // SAFETY: Passing `PCWSTR::null()` selects real-time performance data; `query` is a valid out pointer.
        let status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if status != ERROR_SUCCESS.0 {
            return Err(PdhError::OpenQuery { status });
        }
        Ok(Self { query })
    }

    /// Adds an English-name counter to this query via `PdhAddEnglishCounterW`
    /// so counter paths remain valid on localized (e.g. Chinese) Windows installs.
    pub fn add_english_counter(&mut self, path: &str) -> Result<CounterHandle, PdhError> {
        if path.contains('\0') {
            return Err(PdhError::InvalidPath {
                path: path.to_owned(),
            });
        }
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut counter = PDH_HCOUNTER::default();
        // SAFETY: `self.query` is open, `wide` is NUL-terminated UTF-16, and `counter` is a valid out pointer.
        let status = unsafe {
            PdhAddEnglishCounterW(self.query, PCWSTR::from_raw(wide.as_ptr()), 0, &mut counter)
        };
        if status != ERROR_SUCCESS.0 {
            return Err(PdhError::AddCounter {
                path: path.to_owned(),
                status,
            });
        }
        Ok(CounterHandle::from_raw(counter))
    }

    /// Collects a fresh raw sample for every counter registered in this query.
    pub fn collect(&self) -> Result<(), PdhError> {
        // SAFETY: `self.query` is a valid open PDH query.
        let status = unsafe { PdhCollectQueryData(self.query) };
        if status != ERROR_SUCCESS.0 {
            return Err(PdhError::Collect { status });
        }
        Ok(())
    }

    /// Reads a single formatted `f64` value (without capping percentage counters at 100%).
    ///
    /// Returns `Ok(None)` when the counter has no data yet (e.g. first sample of a rate
    /// counter, missing transient instance, `PDH_INVALID_DATA`, or `PDH_NO_DATA`).
    pub fn get_f64(&self, handle: CounterHandle) -> Result<Option<f64>, PdhError> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        // SAFETY: `handle` refers to a counter belonging to `self.query`; `value` is a valid out pointer.
        let status = unsafe {
            PdhGetFormattedCounterValue(handle.as_raw(), PDH_FMT_DOUBLE_NOCAP, None, &mut value)
        };

        if status != ERROR_SUCCESS.0 {
            if is_no_data_status(status) {
                return Ok(None);
            }
            return Err(PdhError::GetValue { status });
        }

        if !is_valid_cstatus(value.CStatus) {
            if is_no_data_status(value.CStatus) {
                return Ok(None);
            }
            return Err(PdhError::GetValue {
                status: value.CStatus,
            });
        }

        // SAFETY: We requested `PDH_FMT_DOUBLE` and verified `ERROR_SUCCESS` + valid `CStatus`.
        let v = unsafe { value.Anonymous.doubleValue };
        if v.is_finite() {
            Ok(Some(v))
        } else {
            Ok(None)
        }
    }

    /// Reads all active instances of a wildcard counter in one batch via
    /// `PdhGetFormattedCounterArrayW`.
    ///
    /// Handles aligned buffer allocation and retries up to 2 times if the number of
    /// instances grows between the sizing query and the data query.
    pub fn get_wildcard_array(&self, handle: CounterHandle) -> Result<Vec<WildcardItem>, PdhError> {
        let raw_handle = handle.as_raw();
        let mut buffer_size: u32 = 0;
        let mut item_count: u32 = 0;

        // First call with null buffer to query required byte size.
        // SAFETY: Passing `None` buffer queries `buffer_size` and `item_count`.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                raw_handle,
                PDH_FMT_DOUBLE_NOCAP,
                &mut buffer_size,
                &mut item_count,
                None,
            )
        };

        if is_no_data_status(status) {
            return Ok(Vec::new());
        }
        if status == ERROR_SUCCESS.0 {
            if item_count == 0 || buffer_size == 0 {
                return Ok(Vec::new());
            }
        } else if status != PDH_MORE_DATA {
            return Err(PdhError::GetWildcardArray { status });
        }

        let elem_size = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();

        for attempt in 0..=WILDCARD_MAX_RETRIES {
            if buffer_size == 0 {
                return Ok(Vec::new());
            }

            let elem_count = (buffer_size as usize).div_ceil(elem_size).max(1);
            let mut buf: Vec<MaybeUninit<PDH_FMT_COUNTERVALUE_ITEM_W>> =
                Vec::with_capacity(elem_count);
            let alloc_bytes =
                u32::try_from(elem_count.saturating_mul(elem_size)).unwrap_or(u32::MAX);
            let mut call_buf_size = alloc_bytes;
            let mut call_item_count: u32 = 0;

            // SAFETY: `buf` has capacity for `elem_count` properly aligned
            // `PDH_FMT_COUNTERVALUE_ITEM_W` elements (`alloc_bytes` writable bytes).
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    raw_handle,
                    PDH_FMT_DOUBLE_NOCAP,
                    &mut call_buf_size,
                    &mut call_item_count,
                    Some(buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>()),
                )
            };

            if status == ERROR_SUCCESS.0 {
                let count = (call_item_count as usize).min(elem_count);
                let mut items = Vec::with_capacity(count);
                for idx in 0..count {
                    // SAFETY: `PdhGetFormattedCounterArrayW` succeeded and initialized the first
                    // `count` `PDH_FMT_COUNTERVALUE_ITEM_W` entries in `buf`.
                    let item = unsafe { buf.as_ptr().add(idx).read().assume_init() };
                    if !is_valid_cstatus(item.FmtValue.CStatus) {
                        continue;
                    }
                    if item.szName.is_null() {
                        continue;
                    }
                    // SAFETY: PDH writes valid NUL-terminated UTF-16 strings inside `buf`.
                    let instance_name = unsafe { String::from_utf16_lossy(item.szName.as_wide()) };
                    // SAFETY: Format requested `PDH_FMT_DOUBLE` and `CStatus` is valid.
                    let value = unsafe { item.FmtValue.Anonymous.doubleValue };
                    if !value.is_finite() {
                        continue;
                    }
                    items.push(WildcardItem {
                        instance_name,
                        value,
                    });
                }
                return Ok(items);
            }

            if is_no_data_status(status) {
                return Ok(Vec::new());
            }

            if status == PDH_MORE_DATA && attempt < WILDCARD_MAX_RETRIES {
                buffer_size = if call_buf_size > alloc_bytes {
                    call_buf_size
                } else {
                    alloc_bytes.saturating_mul(2)
                };
                continue;
            }

            return Err(PdhError::GetWildcardArray { status });
        }

        Err(PdhError::GetWildcardArray {
            status: PDH_MORE_DATA,
        })
    }
}

#[inline]
fn is_valid_cstatus(cstatus: u32) -> bool {
    cstatus == PDH_CSTATUS_VALID_DATA || cstatus == PDH_CSTATUS_NEW_DATA
}

#[inline]
fn is_no_data_status(status: u32) -> bool {
    matches!(
        status,
        PDH_INVALID_DATA
            | PDH_NO_DATA
            | PDH_CSTATUS_INVALID_DATA
            | PDH_CSTATUS_NO_INSTANCE
            | PDH_CALC_NEGATIVE_DENOMINATOR
            | PDH_CALC_NEGATIVE_TIMEBASE
            | PDH_CALC_NEGATIVE_VALUE
    )
}

#[inline]
fn parse_hex_u32(s: &str) -> Option<u32> {
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    if hex.is_empty() {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

#[inline]
fn parse_luid_pair(s: &str) -> Option<u64> {
    let (hi_str, lo_str) = s.split_once('_')?;
    let hi = parse_hex_u32(hi_str)?;
    let lo = parse_hex_u32(lo_str)?;
    Some(((hi as u64) << 32) | (lo as u64))
}

/// Parses a `\GPU Engine(*)` instance name into a [`GpuEngineKey`].
///
/// Example: `"pid_1234_luid_0x00000000_0x00012345_phys_0_eng_0_engtype_3D"`.
/// Preserves underscores in `eng_type` (e.g., `"Graphics_1"`, `"Video_Decode_0"`).
pub fn parse_gpu_engine_instance(name: &str) -> Option<GpuEngineKey> {
    let rest = name.strip_prefix("pid_")?;
    let (pid_str, rest) = rest.split_once("_luid_")?;
    let pid = pid_str.parse::<u32>().ok()?;

    let (luid_str, rest) = rest.split_once("_phys_")?;
    let luid = parse_luid_pair(luid_str)?;

    let (phys_str, rest) = rest.split_once("_eng_")?;
    let phys = phys_str.parse::<u32>().ok()?;

    let (eng_str, eng_type) = rest.split_once("_engtype_")?;
    let eng = eng_str.parse::<u32>().ok()?;

    if eng_type.is_empty() {
        return None;
    }

    Some(GpuEngineKey {
        pid,
        luid,
        phys,
        eng,
        eng_type: eng_type.to_owned(),
    })
}

/// Parses the 64-bit LUID from a `\GPU Adapter Memory(*)` instance name.
///
/// Example: `"luid_0x00000000_0x00012345_phys_0"` -> `Some(0x0000_0000_0001_2345)`.
pub fn parse_gpu_adapter_luid(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("luid_")?;
    let luid_part = match rest.split_once("_phys_") {
        Some((luid_str, phys_rest)) => {
            if phys_rest.is_empty() {
                return None;
            }
            // Validate leading physical adapter index (allowing optional extra suffixes like `_node_0`).
            let phys_str = phys_rest.split('_').next().unwrap_or("");
            phys_str.parse::<u32>().ok()?;
            luid_str
        }
        None => rest,
    };
    parse_luid_pair(luid_part)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_gpu_engine_standard_3d() {
        let key = parse_gpu_engine_instance(
            "pid_1234_luid_0x00000000_0x00012345_phys_0_eng_0_engtype_3D",
        )
        .expect("should parse standard 3D engine instance");

        assert_eq!(
            key,
            GpuEngineKey {
                pid: 1234,
                luid: 0x0000_0000_0001_2345,
                phys: 0,
                eng: 0,
                eng_type: "3D".to_string(),
            }
        );
    }

    #[test]
    fn parse_gpu_engine_high_luid_and_video_decode() {
        let key = parse_gpu_engine_instance(
            "pid_42000_luid_0x000000AB_0xCDEF1234_phys_1_eng_7_engtype_VideoDecode",
        )
        .expect("should parse non-zero high LUID and VideoDecode");

        assert_eq!(
            key,
            GpuEngineKey {
                pid: 42000,
                luid: 0x0000_00AB_CDEF_1234,
                phys: 1,
                eng: 7,
                eng_type: "VideoDecode".to_string(),
            }
        );
    }

    #[test]
    fn parse_gpu_engine_preserves_underscores_in_engtype() {
        let key1 = parse_gpu_engine_instance(
            "pid_999_luid_0x00000000_0x0001a2b3_phys_0_eng_3_engtype_Graphics_1",
        )
        .expect("should parse Graphics_1");
        assert_eq!(key1.eng_type, "Graphics_1");
        assert_eq!(key1.luid, 0x0000_0000_0001_A2B3);

        let key2 = parse_gpu_engine_instance(
            "pid_999_luid_0x00000000_0x0001A2B3_phys_0_eng_12_engtype_Video_Codec_0",
        )
        .expect("should parse multi-underscore engtype");
        assert_eq!(key2.eng, 12);
        assert_eq!(key2.eng_type, "Video_Codec_0");

        let key3 = parse_gpu_engine_instance(
            "pid_4096_luid_0x00000000_0x0001A8E1_phys_0_eng_5_engtype_High Priority 3D",
        )
        .expect("should parse engtype with spaces");
        assert_eq!(key3.eng, 5);
        assert_eq!(key3.eng_type, "High Priority 3D");
    }

    #[test]
    fn add_english_counter_rejects_interior_nul() {
        let mut q = PdhQuery::new().expect("PdhOpenQueryW should succeed");
        let err = q
            .add_english_counter("\\Processor Information(_Total)\\\0Bad")
            .expect_err("interior NUL path must fail");
        assert!(matches!(err, PdhError::InvalidPath { .. }));
        assert_eq!(err.status(), None);
    }

    #[test]
    fn parse_gpu_engine_rejects_malformed() {
        let bad_cases = [
            "",
            "luid_0x00000000_0x00012345_phys_0",
            "pid_abc_luid_0x00000000_0x00012345_phys_0_eng_0_engtype_3D",
            "pid_1234_luid_00000000_0x00012345_phys_0_eng_0_engtype_3D",
            "pid_1234_luid_0x00000000_phys_0_eng_0_engtype_3D",
            "pid_1234_luid_0x100000000_0x00012345_phys_0_eng_0_engtype_3D",
            "pid_1234_luid_0x00000000_0x00012345_phys_x_eng_0_engtype_3D",
            "pid_1234_luid_0x00000000_0x00012345_phys_0_eng_x_engtype_3D",
            "pid_1234_luid_0x00000000_0x00012345_phys_0_eng_0_engtype_",
            "pid_1234_luid_0x00000000_0x00012345_phys_0_eng_0",
        ];

        for case in bad_cases {
            assert_eq!(
                parse_gpu_engine_instance(case),
                None,
                "expected None for malformed engine instance: {case:?}"
            );
        }
    }

    #[test]
    fn parse_gpu_adapter_luid_valid_cases() {
        assert_eq!(
            parse_gpu_adapter_luid("luid_0x00000000_0x00012345_phys_0"),
            Some(0x0000_0000_0001_2345)
        );
        assert_eq!(
            parse_gpu_adapter_luid("luid_0x00000001_0xDEADbeef_phys_2"),
            Some(0x0000_0001_DEAD_BEEF)
        );
        assert_eq!(
            parse_gpu_adapter_luid("luid_0x00000000_0x00015C7D"),
            Some(0x0000_0000_0001_5C7D)
        );
    }

    #[test]
    fn parse_gpu_adapter_luid_rejects_malformed() {
        let bad_cases = [
            "",
            "0x00000000_0x00012345_phys_0",
            "pid_1234_luid_0x00000000_0x00012345_phys_0",
            "luid_0x00000000",
            "luid_0x00000000_",
            "luid_0xZZZZ_0x00012345_phys_0",
            "luid_0x00000000_0x00012345_phys_",
            "luid_0x00000000_0x00012345_phys_abc",
            "luid_0x00000000_0x00012345_extra_stuff",
        ];

        for case in bad_cases {
            assert_eq!(
                parse_gpu_adapter_luid(case),
                None,
                "expected None for malformed adapter instance: {case:?}"
            );
        }
    }
}
