//! Platform-unified local time zone source abstraction (GNU `timefns.c` / `w32.c`).
//!
//! All host-specific time zone lookups, DST resolution, `TZ` environment
//! synchronization, and UTC abbreviation rules funnel through [`LocalZone`] so
//! `timefns/mod.rs` keeps one `ZoneRule` dispatch path across Unix and Windows.

#[cfg(not(unix))]
use super::decode_epoch_secs;
use super::{
    CalendarTime, DecodedTime, Flow, TmIsDst, ZoneAbbreviation, numeric_zone_abbrev,
    time_error_overflow,
};
#[cfg(unix)]
use super::{
    format_fixed_offset_name, tz_string_for_fixed_offset, tz_string_for_named_offset, with_tz_env,
};
use neovm_value::error::signal;
use neovm_value::value::Value;

/// Broken-down local instant together with its UTC offset, DST indicator, and
/// time zone abbreviation/name.
pub(super) struct LocalInstant {
    pub(super) time: DecodedTime,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) yday: i32,
    pub(super) utcoff: i64,
    /// `< 0`: unknown, `0`: standard time, `> 0`: daylight saving time.
    pub(super) isdst: i32,
    /// The platform C library's `%Z` for this instant, undecoded. Empty when
    /// the library reports no name.
    pub(super) zone_name: ZoneAbbreviation,
}

impl LocalInstant {
    pub(super) fn dst_lisp_value(&self) -> Value {
        match self.isdst {
            n if n < 0 => Value::fixnum(-1),
            0 => Value::NIL,
            _ => Value::T,
        }
    }
}

/// Day-of-year (0-based, `0..=365`) for a valid proleptic Gregorian date.
#[cfg(not(unix))]
fn day_of_year(year: i64, month: i64, day: i64) -> i32 {
    const CUM_DAYS: [[i64; 12]; 2] = [
        [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334],
        [0, 31, 60, 91, 121, 152, 182, 213, 244, 274, 305, 335],
    ];
    let leap = usize::from((year % 4 == 0 && year % 100 != 0) || (year % 400 == 0));
    let m = (month - 1).clamp(0, 11) as usize;
    (CUM_DAYS[leap][m] + (day - 1)) as i32
}

/// Clamp a fixed zone offset (in seconds) to +/-24h.
#[cfg(not(unix))]
fn fixed_offset_clamped(offset: i64) -> i64 {
    offset.clamp(-86_400, 86_400)
}

/// Unified host time-zone backend.
pub(super) struct LocalZone;

#[cfg(unix)]
impl LocalZone {
    /// Refresh the C library's cached TZ rules after changing `TZ`.
    pub(super) fn refresh_tz_env() {
        unsafe extern "C" {
            fn tzset();
        }
        // SAFETY: `tzset` takes no pointer arguments; callers serialize
        // timezone mutations through `tz_env_lock()`.
        unsafe {
            tzset();
        }
    }

    /// Resolve `epoch_secs` under the currently active process `TZ` (or system
    /// wall clock when `TZ` is unset). Caller must hold `LocalTzReadGuard` or
    /// `ScopedTzEnv`.
    pub(super) fn resolve_local(epoch_secs: i64) -> Result<LocalInstant, Flow> {
        let mut time_val: libc::time_t = epoch_secs as libc::time_t;
        // SAFETY: `libc::tm` is a C POD struct where all-zero bits are valid;
        // `localtime_r` overwrites every field on success.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        // SAFETY: both pointers are valid for the duration of the call.
        let tm_ptr = unsafe { libc::localtime_r(&mut time_val as *mut _, &mut tm as *mut _) };
        if tm_ptr.is_null() {
            return Err(signal(
                "error",
                vec![Value::string("Invalid time specification")],
            ));
        }
        let utcoff = tm.tm_gmtoff as i64;
        let zone_name = if tm.tm_zone.is_null() {
            ZoneAbbreviation::from(format_fixed_offset_name(utcoff))
        } else {
            // SAFETY: `tm_zone` points at a NUL-terminated string owned by libc.
            ZoneAbbreviation::from(unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) }.to_bytes())
        };
        Ok(LocalInstant {
            time: DecodedTime {
                sec: tm.tm_sec as i64,
                min: tm.tm_min as i64,
                hour: tm.tm_hour as i64,
                day: tm.tm_mday as i64,
                month: tm.tm_mon as i64 + 1,
                year: tm.tm_year as i64 + 1900,
                dow: tm.tm_wday as i64,
            },
            yday: tm.tm_yday,
            utcoff,
            isdst: tm.tm_isdst,
            zone_name,
        })
    }

    /// GNU's UTC zone abbreviation (`src/timefns.c:198-199, 249-254`):
    /// `utc_tz` is NULL so `gmtime_r` supplies glibc `"GMT"` or Darwin `"UTC"`.
    pub(super) fn utc_abbreviation(epoch_secs: i64) -> ZoneAbbreviation {
        let value: libc::time_t = epoch_secs as libc::time_t;
        // SAFETY: `libc::tm` is a C POD struct where all-zero bits are valid;
        // `gmtime_r` overwrites every field on success.
        let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
        // SAFETY: `tm` is a valid out-parameter for the call.
        let converted = unsafe { libc::gmtime_r(&value, &mut tm) };
        if converted.is_null() || tm.tm_zone.is_null() {
            return ZoneAbbreviation::from(numeric_zone_abbrev(0));
        }
        // SAFETY: `tm_zone` points at a NUL-terminated string owned by libc.
        let name =
            ZoneAbbreviation::from(unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) }.to_bytes());
        if name.is_empty() {
            ZoneAbbreviation::from(numeric_zone_abbrev(0))
        } else {
            name
        }
    }

    /// Resolve an explicit numeric or `(OFFSET NAME)` ZONE through libc so
    /// libc's clamping and short-name validation match GNU `tzlookup`.
    pub(super) fn resolve_fixed_offset(
        offset: i64,
        name: Option<&str>,
        epoch_secs: i64,
    ) -> Result<LocalInstant, Flow> {
        let tz_string = match name {
            Some(abbr) => tz_string_for_named_offset(offset, abbr),
            None => tz_string_for_fixed_offset(offset),
        };
        // libc reports no name for a zone it rejects, an abbreviation under
        // three characters among them. `Fcurrent_time_zone` is where GNU
        // turns an empty name into the numeric zone (src/timefns.c:1935-1957).
        with_tz_env(Some(&tz_string), || Self::resolve_local(epoch_secs))
    }

    /// Reverse-convert a broken-down local time honoring DST rules and `isdst`.
    /// Caller must hold `LocalTzReadGuard` or `ScopedTzEnv`.
    pub(super) fn mktime_local(calendar: CalendarTime, isdst: TmIsDst) -> Result<i64, Flow> {
        match super::mktime::mktime_calendar(calendar, isdst.to_c()) {
            Ok(seconds) => Ok(seconds),
            Err(super::mktime::MktimeError::Overflow) => Err(time_error_overflow()),
            Err(super::mktime::MktimeError::Invalid) => Err(super::time_spec_invalid()),
        }
    }

    /// Reverse-convert a broken-down time in an explicit numeric/named ZONE.
    pub(super) fn encode_fixed_offset(
        calendar: CalendarTime,
        offset: i64,
        name: Option<&str>,
    ) -> Result<i64, Flow> {
        let tz_string = match name {
            Some(abbr) => tz_string_for_named_offset(offset, abbr),
            None => tz_string_for_fixed_offset(offset),
        };
        with_tz_env(Some(&tz_string), || {
            Self::mktime_local(calendar, TmIsDst::Auto)
        })
    }
}

#[cfg(windows)]
mod win32_impl {
    use super::*;
    use std::ffi::{OsStr, OsString, c_int, c_long};
    use std::os::windows::ffi::OsStrExt;
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::Globalization::{
        GetACP, GetLocaleInfoW, GetUserDefaultLCID, LOCALE_IDEFAULTANSICODEPAGE,
        WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
    };
    use windows_sys::Win32::System::Time::{
        DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, GetTimeZoneInformation,
        GetTimeZoneInformationForYear, SystemTimeToTzSpecificLocalTime,
        SystemTimeToTzSpecificLocalTimeEx, TIME_ZONE_INFORMATION,
    };

    /// Last `TZ` value mirrored into MS UCRT via `_wputenv_s`:
    /// - `None`: never mirrored in this process yet
    /// - `Some(None)`: mirrored as unset/empty
    /// - `Some(Some(val))`: mirrored as `TZ=val`
    ///
    /// `_tzset` runs only when this value changes. GNU calls `tzset` before
    /// every `localtime` (`src/w32.c:10334`) because the CRT can ignore a
    /// zone change for up to a minute. This cache invalidates on a `TZ`
    /// change instead. The system-zone name does not involve the CRT's
    /// timezone state.
    fn last_mirrored_tz() -> &'static Mutex<Option<Option<OsString>>> {
        static CACHE: OnceLock<Mutex<Option<Option<OsString>>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(None))
    }

    const TIME_ZONE_ID_INVALID: u32 = u32::MAX;
    const WIN32_MIN_YEAR: i64 = 1601;
    const WIN32_MAX_YEAR: i64 = 30_827;

    /// MSVC UCRT `struct tm` layout (9 `c_int` fields).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct WinTm {
        tm_sec: c_int,
        tm_min: c_int,
        tm_hour: c_int,
        tm_mday: c_int,
        tm_mon: c_int,
        tm_year: c_int,
        tm_wday: c_int,
        tm_yday: c_int,
        tm_isdst: c_int,
    }

    unsafe extern "C" {
        fn _wputenv_s(varname: *const u16, value_string: *const u16) -> c_int;
        fn _tzset();
        fn _localtime64_s(tm_dest: *mut WinTm, source_time: *const i64) -> c_int;
        fn _get_tzname(
            p_return_value: *mut usize,
            buffer: *mut u8,
            size_in_bytes: usize,
            index: c_int,
        ) -> c_int;
        fn _get_timezone(seconds: *mut c_long) -> c_int;
        fn _get_daylight(hours: *mut c_int) -> c_int;
        fn _get_dstbias(seconds: *mut c_long) -> c_int;
        fn __dstbias() -> *mut c_long;
    }

    fn utf16_nul_terminated(s: &OsStr) -> Vec<u16> {
        let mut wide: Vec<u16> = s.encode_wide().take_while(|&u| u != 0).collect();
        wide.push(0);
        wide
    }

    /// Synchronize the Win32 `TZ` environment variable into the MS UCRT
    /// environment block (`_environ` / `_wenviron`) only when it changed,
    /// then call `_tzset()` and apply GNU Emacs's `w32_fix_tzset()`
    /// (`src/w32.c:10309-10325`).
    ///
    /// Rust's `std::env::set_var` updates Win32 `SetEnvironmentVariableW`,
    /// which UCRT `_tzset()` does not observe until mirrored via `_wputenv_s`.
    /// A steady-state lookup does not call `_tzset` again.
    pub(super) fn sync_ucrt_tz_from_env() {
        const TZ_KEY: [u16; 3] = [b'T' as u16, b'Z' as u16, 0];
        let current = std::env::var_os("TZ").filter(|v| !v.is_empty());
        let is_set = current.is_some();

        let mut cached = last_mirrored_tz()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if cached.as_ref() == Some(&current) {
            return;
        }
        let wide_val = match &current {
            Some(v) => utf16_nul_terminated(v),
            None => vec![0u16],
        };
        // SAFETY: both pointers are NUL-terminated UTF-16 buffers, and
        // callers serialize timezone mutations under `tz_env_lock()`.
        if unsafe { _wputenv_s(TZ_KEY.as_ptr(), wide_val.as_ptr()) } != 0 {
            return;
        }
        *cached = Some(current);
        drop(cached);

        // SAFETY: `_tzset`, `_get_daylight`, `_get_dstbias`, and `__dstbias`
        // operate on UCRT's process-global timezone state; callers hold
        // `tz_env_lock()`.
        unsafe {
            _tzset();
            if is_set {
                // GNU `w32_fix_tzset` (`src/w32.c:10312-10325`): when `TZ` is
                // defined in the environment, UCRT `_tzset` updates `_daylight`
                // but leaves `_dstbias` at 0 if the prior zone had no DST.
                let mut daylight: c_int = 0;
                let mut dstbias: c_long = 0;
                if _get_daylight(&mut daylight) == 0
                    && _get_dstbias(&mut dstbias) == 0
                    && daylight != 0
                    && dstbias == 0
                {
                    // SAFETY: UCRT's `__dstbias()` returns a valid, non-null,
                    // aligned mutable pointer to the CRT's process-global
                    // `_dstbias` `c_long`, serialized under `tz_env_lock()`.
                    *__dstbias() = -3600;
                }
            }
        }
    }

    /// The bytes of UCRT `tzname[index]` while `TZ` is set: the name as it
    /// stands in the `TZ` string (`EST`, `EDT`, ...).
    fn read_ucrt_tzname(index: c_int) -> ZoneAbbreviation {
        let mut required: usize = 0;
        let mut buf = [0u8; 128];
        // SAFETY: `buf` is valid for `buf.len()` bytes and `index` is 0 or 1.
        let rc = unsafe { _get_tzname(&mut required, buf.as_mut_ptr(), buf.len(), index) };
        if rc == 0 && required > 0 {
            let len = buf
                .iter()
                .take(required.min(buf.len()))
                .position(|&b| b == 0)
                .unwrap_or(required.saturating_sub(1).min(buf.len()));
            return ZoneAbbreviation::from(&buf[..len]);
        }
        if required > buf.len() {
            let mut heap_buf = vec![0u8; required];
            let mut written: usize = 0;
            // SAFETY: `heap_buf` has `required` bytes allocated.
            if unsafe { _get_tzname(&mut written, heap_buf.as_mut_ptr(), heap_buf.len(), index) }
                == 0
            {
                let len = heap_buf
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(heap_buf.len());
                return ZoneAbbreviation::from(&heap_buf[..len]);
            }
        }
        ZoneAbbreviation::default()
    }

    /// The code page of the CRT locale the official GNU Emacs 31.1 Windows
    /// binary runs in. That binary links `msvcrt.dll`: `setlocale (LC_ALL,
    /// "")` selects the user's default locale (`src/emacs.c:1653`), whose
    /// ANSI code page it is named by. `LC_ALL=C` in the environment keeps the
    /// C locale (`src/emacs.c:1646-1652`), which encodes with the system ANSI
    /// code page.
    fn gnu_crt_locale_code_page() -> u32 {
        if std::env::var_os("LC_ALL").is_some_and(|value| value == *"C") {
            // SAFETY: process query without arguments.
            return unsafe { GetACP() };
        }
        let mut buffer = [0u16; 16];
        // SAFETY: the user default LCID names a valid locale and `buffer` is
        // writable for its whole length.
        let len = unsafe {
            GetLocaleInfoW(
                GetUserDefaultLCID(),
                LOCALE_IDEFAULTANSICODEPAGE,
                buffer.as_mut_ptr(),
                buffer.len() as i32,
            )
        };
        if len > 1
            && let Ok(page) = String::from_utf16_lossy(&buffer[..len as usize - 1])
                .trim()
                .parse::<u32>()
            && page != 0
        {
            return page;
        }
        // SAFETY: process query without arguments.
        unsafe { GetACP() }
    }

    /// One OS zone name as that CRT's `tzset` reports it (`src/w32.c:10334`):
    /// encoded with the CRT locale's code page, and empty when a character
    /// has no byte in it. msvcrt measured on 2026-12-12 with Chinese zone
    /// names: CP936 gives the GBK names; the C locale, CP1252, CP932 and an
    /// unsupported UTF-8 locale all give empty names. This process links
    /// UCRT instead, which fills `?` and names the locale by the system ANSI
    /// page, so its `tzname` is not the GNU binary's.
    fn gnu_crt_zone_name(wide: &[u16], code_page: u32) -> ZoneAbbreviation {
        let len = wide
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(wide.len());
        let mut used_default: i32 = 0;
        // SAFETY: `wide[..len]` is readable for `len` units, a null output
        // buffer only sizes the result, and `used_default` is a valid pointer.
        let needed = unsafe {
            WideCharToMultiByte(
                code_page,
                WC_NO_BEST_FIT_CHARS,
                wide.as_ptr(),
                len as i32,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                &mut used_default,
            )
        };
        if needed <= 0 || used_default != 0 {
            return ZoneAbbreviation::default();
        }
        let mut bytes = vec![0u8; needed as usize];
        // SAFETY: `bytes` has room for `needed` bytes; the other arguments are
        // as in the sizing call.
        let wrote = unsafe {
            WideCharToMultiByte(
                code_page,
                WC_NO_BEST_FIT_CHARS,
                wide.as_ptr(),
                len as i32,
                bytes.as_mut_ptr(),
                needed,
                std::ptr::null(),
                &mut used_default,
            )
        };
        if wrote <= 0 || used_default != 0 {
            return ZoneAbbreviation::default();
        }
        bytes.truncate(wrote as usize);
        ZoneAbbreviation::from(bytes)
    }

    /// The `%Z` name GNU reports for the system zone (`TZ` unset): the OS
    /// zone name encoded by the GNU binary's CRT. A name that CRT cannot
    /// encode is empty, which `Fcurrent_time_zone` turns into the numeric
    /// zone (`src/timefns.c:1935-1957`).
    fn gnu_system_zone_name(wide: &[u16]) -> ZoneAbbreviation {
        gnu_crt_zone_name(wide, gnu_crt_locale_code_page())
    }

    /// Resolve `epoch_secs` against MS UCRT when `TZ` is set in the environment
    /// (matching GNU `emacs_localtime_rz` -> `_tzset` + `w32_fix_tzset` +
    /// `localtime_r` + `strftime("%Z")` / `_tzname`).
    fn resolve_via_ucrt(epoch_secs: i64) -> Result<LocalInstant, Flow> {
        sync_ucrt_tz_from_env();
        let mut tm = WinTm::default();
        // SAFETY: `tm` and `epoch_secs` are valid pointers; caller holds the TZ lock.
        let rc = unsafe { _localtime64_s(&mut tm, &epoch_secs) };
        if rc == 0 {
            let year = i64::from(tm.tm_year) + 1900;
            let month = i64::from(tm.tm_mon) + 1;
            let day = i64::from(tm.tm_mday);
            let hour = i64::from(tm.tm_hour);
            let min = i64::from(tm.tm_min);
            let sec = i64::from(tm.tm_sec);
            // Exact GNU `tm_diff(&local_tm, &gmt_tm)` (`src/timefns.c:1933`).
            let local_as_epoch = CalendarTime::try_from([sec, min, hour, day, month, year])
                .map_err(|_| time_error_overflow())?
                .epoch_seconds()?;
            let utcoff = local_as_epoch - epoch_secs;
            let zone_name = read_ucrt_tzname(if tm.tm_isdst > 0 { 1 } else { 0 });
            return Ok(LocalInstant {
                time: DecodedTime {
                    sec,
                    min,
                    hour,
                    day,
                    month,
                    year,
                    dow: i64::from(tm.tm_wday),
                },
                yday: tm.tm_yday,
                utcoff,
                isdst: tm.tm_isdst,
                zone_name,
            });
        }

        // UCRT `_localtime64_s` rejects timestamps whose UTC or local time
        // precedes 1970-01-01 00:00:00 (e.g., epoch 0 in `EST5`) or exceeds
        // year 3000. Fall back to UCRT's parsed `_timezone` and `_tzname[0]`
        // (standard time) so `(current-time-zone 0 "EST5")` and pre-1970
        // timestamps still honor `TZ`.
        let mut tz_secs: c_long = 0;
        // SAFETY: `tz_secs` is a valid out-pointer; `_tzset` already ran.
        let utcoff = if unsafe { _get_timezone(&mut tz_secs) } == 0 {
            -i64::from(tz_secs)
        } else {
            0
        };
        let shifted = epoch_secs
            .checked_add(utcoff)
            .ok_or_else(time_error_overflow)?;
        let time = decode_epoch_secs(shifted)?;
        let zone_name = read_ucrt_tzname(0);
        Ok(LocalInstant {
            yday: day_of_year(time.year, time.month, time.day),
            time,
            utcoff,
            isdst: 0,
            zone_name,
        })
    }

    fn base_tzi_from_dynamic(dtzi: &DYNAMIC_TIME_ZONE_INFORMATION) -> TIME_ZONE_INFORMATION {
        TIME_ZONE_INFORMATION {
            Bias: dtzi.Bias,
            StandardName: dtzi.StandardName,
            StandardDate: dtzi.StandardDate,
            StandardBias: dtzi.StandardBias,
            DaylightName: dtzi.DaylightName,
            DaylightDate: dtzi.DaylightDate,
            DaylightBias: dtzi.DaylightBias,
        }
    }

    /// Resolve `epoch_secs` against the live Windows OS time zone via
    /// `GetDynamicTimeZoneInformation` + `SystemTimeToTzSpecificLocalTimeEx` +
    /// `GetTimeZoneInformationForYear` (when `TZ` is unset).
    ///
    /// This immediately reflects system zone changes (`tzutil /s`) and applies
    /// year-specific Windows DST rules across 1601..=30827 (including pre-1970
    /// timestamps). The offset comes from that conversion. The zone name is
    /// GNU `%Z` (`src/timefns.c:1923`, `lib/strftime.c` `get_tm_zone`): the OS
    /// name encoded by the GNU binary's CRT, not the Win32 UTF-16 display
    /// name.
    fn resolve_via_win32_system_zone(epoch_secs: i64) -> Result<LocalInstant, Flow> {
        let utc = decode_epoch_secs(epoch_secs)?;
        let mut dtzi = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: `dtzi` is a valid mutable out-struct for Win32.
        let dyn_id = unsafe { GetDynamicTimeZoneInformation(&mut dtzi) };
        let use_dynamic = dyn_id != TIME_ZONE_ID_INVALID;
        let fallback_tzi = if use_dynamic {
            base_tzi_from_dynamic(&dtzi)
        } else {
            let mut tzi = TIME_ZONE_INFORMATION::default();
            // SAFETY: `tzi` is a valid mutable out-struct for Win32.
            let std_id = unsafe { GetTimeZoneInformation(&mut tzi) };
            if std_id == TIME_ZONE_ID_INVALID {
                return Ok(LocalInstant {
                    yday: day_of_year(utc.year, utc.month, utc.day),
                    time: utc,
                    utcoff: 0,
                    isdst: 0,
                    zone_name: ZoneAbbreviation::from("UTC"),
                });
            }
            tzi
        };

        if (WIN32_MIN_YEAR..=WIN32_MAX_YEAR).contains(&utc.year) {
            let utc_st = SYSTEMTIME {
                wYear: utc.year as u16,
                wMonth: utc.month as u16,
                wDayOfWeek: utc.dow as u16,
                wDay: utc.day as u16,
                wHour: utc.hour as u16,
                wMinute: utc.min as u16,
                wSecond: utc.sec as u16,
                wMilliseconds: 0,
            };
            let mut local_st = SYSTEMTIME {
                wYear: 0,
                wMonth: 0,
                wDayOfWeek: 0,
                wDay: 0,
                wHour: 0,
                wMinute: 0,
                wSecond: 0,
                wMilliseconds: 0,
            };
            // SAFETY: all pointers reference valid initialized structs.
            let converted = unsafe {
                if use_dynamic {
                    SystemTimeToTzSpecificLocalTimeEx(&dtzi, &utc_st, &mut local_st) != 0
                } else {
                    SystemTimeToTzSpecificLocalTime(&fallback_tzi, &utc_st, &mut local_st) != 0
                }
            };
            if converted {
                let year = i64::from(local_st.wYear);
                let month = i64::from(local_st.wMonth);
                let day = i64::from(local_st.wDay);
                let hour = i64::from(local_st.wHour);
                let min = i64::from(local_st.wMinute);
                let sec = i64::from(local_st.wSecond);
                let dow = i64::from(local_st.wDayOfWeek);
                let local_as_epoch = CalendarTime::try_from([sec, min, hour, day, month, year])
                    .map_err(|_| time_error_overflow())?
                    .epoch_seconds()?;
                let utcoff = local_as_epoch - epoch_secs;

                let mut year_tzi = TIME_ZONE_INFORMATION::default();
                let tzi = if use_dynamic
                    // SAFETY: `dtzi` and `year_tzi` are valid pointers.
                    && unsafe {
                        GetTimeZoneInformationForYear(local_st.wYear, &dtzi, &mut year_tzi) != 0
                    } {
                    year_tzi
                } else {
                    fallback_tzi
                };

                let standard_off = -(i64::from(tzi.Bias) + i64::from(tzi.StandardBias)) * 60;
                let daylight_off = -(i64::from(tzi.Bias) + i64::from(tzi.DaylightBias)) * 60;
                let dst_enabled = !(use_dynamic && dtzi.DynamicDaylightTimeDisabled);
                let has_dst = dst_enabled
                    && tzi.StandardDate.wMonth != 0
                    && tzi.DaylightDate.wMonth != 0
                    && daylight_off != standard_off;
                let is_dst = has_dst && utcoff == daylight_off;
                let zone_name = gnu_system_zone_name(if is_dst {
                    &tzi.DaylightName
                } else {
                    &tzi.StandardName
                });
                return Ok(LocalInstant {
                    time: DecodedTime {
                        sec,
                        min,
                        hour,
                        day,
                        month,
                        year,
                        dow,
                    },
                    yday: day_of_year(year, month, day),
                    utcoff,
                    isdst: i32::from(is_dst),
                    zone_name,
                });
            }
        }

        // Fallback for years outside Win32's 1601..=30827 SYSTEMTIME range:
        // apply the zone's standard bias directly.
        let standard_off =
            -(i64::from(fallback_tzi.Bias) + i64::from(fallback_tzi.StandardBias)) * 60;
        let shifted = epoch_secs
            .checked_add(standard_off)
            .ok_or_else(time_error_overflow)?;
        let time = decode_epoch_secs(shifted)?;
        let zone_name = gnu_system_zone_name(&fallback_tzi.StandardName);
        Ok(LocalInstant {
            yday: day_of_year(time.year, time.month, time.day),
            time,
            utcoff: standard_off,
            isdst: 0,
            zone_name,
        })
    }

    pub(super) fn resolve_local(epoch_secs: i64) -> Result<LocalInstant, Flow> {
        let tz_set = std::env::var_os("TZ").is_some_and(|v| !v.is_empty());
        if tz_set {
            resolve_via_ucrt(epoch_secs)
        } else {
            resolve_via_win32_system_zone(epoch_secs)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{gnu_crt_zone_name, gnu_system_zone_name};
        use crate::emacs_core::timefns::ZoneAbbreviation;

        fn wide(text: &str) -> Vec<u16> {
            text.encode_utf16().chain(std::iter::once(0)).collect()
        }

        /// The official GNU 31.1 Windows binary's msvcrt, measured 2026-12-12
        /// with the zone names in Chinese: CP936 gives the GBK bytes; CP1252,
        /// CP932 and the C locale give empty names.
        #[test]
        fn gnu_crt_zone_name_encodes_with_the_locale_code_page_or_stays_empty() {
            let standard = wide("东部标准时间");
            assert_eq!(
                gnu_crt_zone_name(&standard, 936).as_bytes(),
                [
                    0xB6, 0xAB, 0xB2, 0xBF, 0xB1, 0xEA, 0xD7, 0xBC, 0xCA, 0xB1, 0xBC, 0xE4
                ]
            );
            assert_eq!(
                gnu_crt_zone_name(&wide("东部夏令时"), 936).as_bytes(),
                [0xB6, 0xAB, 0xB2, 0xBF, 0xCF, 0xC4, 0xC1, 0xEE, 0xCA, 0xB1]
            );
            for page in [1252u32, 932, 1251] {
                assert!(gnu_crt_zone_name(&standard, page).is_empty(), "{page}");
            }
            // A character without an exact byte is not replaced by a best fit.
            assert!(gnu_crt_zone_name(&wide("\u{2460}"), 1252).is_empty());
            // ASCII names cross every code page unchanged.
            for page in [936u32, 1252, 932, 65001] {
                assert_eq!(
                    gnu_crt_zone_name(&wide("Eastern Standard Time"), page).as_bytes(),
                    b"Eastern Standard Time",
                    "{page}"
                );
            }
        }

        #[test]
        fn gnu_system_zone_name_follows_the_host_crt_locale() {
            let standard = wide("东部标准时间");
            let name = gnu_system_zone_name(&standard);
            // CP936 on a zh-CN host; a locale that cannot encode the name
            // reports none, and the numeric zone is `Fcurrent_time_zone`'s.
            let expected: &[u8] = if name.is_empty() {
                b""
            } else {
                &[
                    0xB6, 0xAB, 0xB2, 0xBF, 0xB1, 0xEA, 0xD7, 0xBC, 0xCA, 0xB1, 0xBC, 0xE4,
                ]
            };
            assert_eq!(name.as_bytes(), expected);
            // ASCII is encodable in every CRT locale, on every host.
            assert_eq!(
                gnu_system_zone_name(&wide("Eastern Standard Time")).as_bytes(),
                b"Eastern Standard Time"
            );
        }
    }
}

#[cfg(windows)]
impl LocalZone {
    pub(super) fn refresh_tz_env() {
        win32_impl::sync_ucrt_tz_from_env();
    }

    pub(super) fn resolve_local(epoch_secs: i64) -> Result<LocalInstant, Flow> {
        win32_impl::resolve_local(epoch_secs)
    }

    /// GNU 31.1 on Windows (`lib/strftime.c:1101-1102`): `HAVE_STRUCT_TM_TM_ZONE`
    /// is 0 and `utc_tz` is NULL, so `get_tm_zone(0, ...)` returns `"UTC"`.
    pub(super) fn utc_abbreviation(_epoch_secs: i64) -> ZoneAbbreviation {
        ZoneAbbreviation::from("UTC")
    }

    pub(super) fn resolve_fixed_offset(
        offset: i64,
        name: Option<&str>,
        epoch_secs: i64,
    ) -> Result<LocalInstant, Flow> {
        let clamped = fixed_offset_clamped(offset);
        let (eff_offset, zone_name) = match name {
            // A rejected abbreviation leaves the CRT with no name.
            Some(abbr) if abbr.chars().count() < 3 => (0, ZoneAbbreviation::default()),
            Some(abbr) => (clamped, ZoneAbbreviation::from(abbr)),
            None => (
                clamped,
                ZoneAbbreviation::from(numeric_zone_abbrev(clamped)),
            ),
        };
        let shifted = epoch_secs
            .checked_add(eff_offset)
            .ok_or_else(time_error_overflow)?;
        let time = decode_epoch_secs(shifted)?;
        Ok(LocalInstant {
            yday: day_of_year(time.year, time.month, time.day),
            time,
            utcoff: eff_offset,
            isdst: 0,
            zone_name,
        })
    }

    pub(super) fn mktime_local(calendar: CalendarTime, isdst: TmIsDst) -> Result<i64, Flow> {
        match super::mktime::mktime_calendar(calendar, isdst.to_c()) {
            Ok(seconds) => Ok(seconds),
            Err(super::mktime::MktimeError::Overflow) => Err(time_error_overflow()),
            Err(super::mktime::MktimeError::Invalid) => Err(super::time_spec_invalid()),
        }
    }

    pub(super) fn encode_fixed_offset(
        calendar: CalendarTime,
        offset: i64,
        name: Option<&str>,
    ) -> Result<i64, Flow> {
        let eff_offset = match name {
            Some(abbr) if abbr.chars().count() < 3 => 0,
            _ => fixed_offset_clamped(offset),
        };
        let seconds = calendar
            .epoch_seconds()?
            .checked_sub(eff_offset)
            .ok_or_else(time_error_overflow)?;
        decode_epoch_secs(seconds)?;
        Ok(seconds)
    }
}

#[cfg(not(any(unix, windows)))]
impl LocalZone {
    pub(super) fn refresh_tz_env() {}

    pub(super) fn resolve_local(epoch_secs: i64) -> Result<LocalInstant, Flow> {
        let time = decode_epoch_secs(epoch_secs)?;
        Ok(LocalInstant {
            yday: day_of_year(time.year, time.month, time.day),
            time,
            utcoff: 0,
            isdst: 0,
            zone_name: ZoneAbbreviation::from("UTC"),
        })
    }

    pub(super) fn utc_abbreviation(_epoch_secs: i64) -> ZoneAbbreviation {
        ZoneAbbreviation::from("UTC")
    }

    pub(super) fn resolve_fixed_offset(
        offset: i64,
        name: Option<&str>,
        epoch_secs: i64,
    ) -> Result<LocalInstant, Flow> {
        let clamped = fixed_offset_clamped(offset);
        let (eff_offset, zone_name) = match name {
            // A rejected abbreviation leaves the CRT with no name.
            Some(abbr) if abbr.chars().count() < 3 => (0, ZoneAbbreviation::default()),
            Some(abbr) => (clamped, ZoneAbbreviation::from(abbr)),
            None => (
                clamped,
                ZoneAbbreviation::from(numeric_zone_abbrev(clamped)),
            ),
        };
        let shifted = epoch_secs
            .checked_add(eff_offset)
            .ok_or_else(time_error_overflow)?;
        let time = decode_epoch_secs(shifted)?;
        Ok(LocalInstant {
            yday: day_of_year(time.year, time.month, time.day),
            time,
            utcoff: eff_offset,
            isdst: 0,
            zone_name,
        })
    }

    pub(super) fn mktime_local(calendar: CalendarTime, _isdst: TmIsDst) -> Result<i64, Flow> {
        calendar.epoch_seconds()
    }

    pub(super) fn encode_fixed_offset(
        calendar: CalendarTime,
        offset: i64,
        name: Option<&str>,
    ) -> Result<i64, Flow> {
        let eff_offset = match name {
            Some(abbr) if abbr.chars().count() < 3 => 0,
            _ => fixed_offset_clamped(offset),
        };
        let seconds = calendar
            .epoch_seconds()?
            .checked_sub(eff_offset)
            .ok_or_else(time_error_overflow)?;
        decode_epoch_secs(seconds)?;
        Ok(seconds)
    }
}
