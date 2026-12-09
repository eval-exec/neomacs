//! Windows-only local time zone contract tests (GitHub #953).
//!
//! Exercises the Windows `LocalZone` backend against the live OS system time
//! zone (set deterministically in CI via `tzutil /s`), `TZ` environment
//! variables (`CST-8`, `EST5EDT` with GNU `w32_fix_tzset`), DST transitions,
//! `format-time-string`, `decode-time`, `encode-time`, `'wall`, and
//! `set-time-zone-rule`.

use super::*;
use crate::emacs_core::format_time_entries::builtin_format_time_string;
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, GetTimeZoneInformationForYear,
    SystemTimeToTzSpecificLocalTimeEx, TIME_ZONE_INFORMATION,
};

const TIME_ZONE_ID_INVALID: u32 = u32::MAX;
/// 2024-01-15 12:00:00 UTC (northern hemisphere winter / standard time).
const WINTER_2024: i64 = 1_705_320_000;
/// 2024-07-15 12:00:00 UTC (northern hemisphere summer / daylight time).
const SUMMER_2024: i64 = 1_721_044_800;

struct ScopedProcessTz {
    previous: Option<std::ffi::OsString>,
}

impl ScopedProcessTz {
    fn set(val: Option<&str>) -> Self {
        let previous = std::env::var_os("TZ");
        match val {
            // SAFETY: serialized by `tz_test_lock()`.
            Some(v) => unsafe { std::env::set_var("TZ", v) },
            // SAFETY: serialized by `tz_test_lock()`.
            None => unsafe { std::env::remove_var("TZ") },
        }
        reset_timefns_thread_locals();
        Self { previous }
    }
}

impl Drop for ScopedProcessTz {
    fn drop(&mut self) {
        match &self.previous {
            // SAFETY: serialized by `tz_test_lock()`.
            Some(v) => unsafe { std::env::set_var("TZ", v) },
            // SAFETY: serialized by `tz_test_lock()`.
            None => unsafe { std::env::remove_var("TZ") },
        }
        reset_timefns_thread_locals();
    }
}

fn decode_utf16_z(buf: &[u16]) -> String {
    let len = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn win32_dynamic_tzi() -> DYNAMIC_TIME_ZONE_INFORMATION {
    let mut dtzi = DYNAMIC_TIME_ZONE_INFORMATION::default();
    // SAFETY: `dtzi` is a valid out-parameter.
    let id = unsafe { GetDynamicTimeZoneInformation(&mut dtzi) };
    assert_ne!(
        id, TIME_ZONE_ID_INVALID,
        "GetDynamicTimeZoneInformation failed on Windows host"
    );
    dtzi
}

fn win32_expected_offset_name_dst(
    dtzi: &DYNAMIC_TIME_ZONE_INFORMATION,
    epoch_secs: i64,
) -> (i64, String, bool) {
    let utc = decode_epoch_secs(epoch_secs).expect("valid UTC epoch");
    let utc_st = SYSTEMTIME {
        wYear: utc.year_for_test() as u16,
        wMonth: utc.month_for_test() as u16,
        wDayOfWeek: utc.dow_for_test() as u16,
        wDay: utc.day_for_test() as u16,
        wHour: utc.hour_for_test() as u16,
        wMinute: utc.min_for_test() as u16,
        wSecond: utc.sec_for_test() as u16,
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
    let ok = unsafe { SystemTimeToTzSpecificLocalTimeEx(dtzi, &utc_st, &mut local_st) != 0 };
    assert!(ok, "SystemTimeToTzSpecificLocalTimeEx failed");

    let local_epoch = neovm_system::emacs_core::timefns::calendar::CalendarTime::try_from([
        i64::from(local_st.wSecond),
        i64::from(local_st.wMinute),
        i64::from(local_st.wHour),
        i64::from(local_st.wDay),
        i64::from(local_st.wMonth),
        i64::from(local_st.wYear),
    ])
    .expect("valid local calendar time")
    .epoch_seconds()
    .expect("valid local epoch");
    let utcoff = local_epoch - epoch_secs;

    let mut year_tzi = TIME_ZONE_INFORMATION::default();
    // SAFETY: `dtzi` and `year_tzi` are valid pointers.
    let got_year =
        unsafe { GetTimeZoneInformationForYear(local_st.wYear, dtzi, &mut year_tzi) != 0 };
    assert!(got_year, "GetTimeZoneInformationForYear failed");

    let std_off = -(i64::from(year_tzi.Bias) + i64::from(year_tzi.StandardBias)) * 60;
    let dst_off = -(i64::from(year_tzi.Bias) + i64::from(year_tzi.DaylightBias)) * 60;
    let is_dst = !dtzi.DynamicDaylightTimeDisabled
        && year_tzi.StandardDate.wMonth != 0
        && year_tzi.DaylightDate.wMonth != 0
        && dst_off != std_off
        && utcoff == dst_off;
    let name = if is_dst {
        decode_utf16_z(&year_tzi.DaylightName)
    } else {
        decode_utf16_z(&year_tzi.StandardName)
    };
    (utcoff, name, is_dst)
}

fn encode_roundtrip_seconds(decoded: Value) -> i64 {
    let encoded = builtin_encode_time(vec![decoded]).expect("encode-time roundtrip succeeds");
    parse_time(&encoded)
        .expect("encoded time parses cleanly")
        .secs
}

#[test]
fn windows_timefns_system_zone_when_tz_unset() {
    crate::test_utils::init_test_tracing();
    let _guard = tz_test_lock();
    let _tz = ScopedProcessTz::set(None);

    let dtzi = win32_dynamic_tzi();
    let key_name = decode_utf16_z(&dtzi.TimeZoneKeyName);
    let (exp_off_0, exp_name_0, exp_dst_0) = win32_expected_offset_name_dst(&dtzi, 0);

    // `(current-time-zone 0)` must match the live Windows system time zone,
    // never a hard-coded `(0 "UTC")` stub.
    let tz_0 = builtin_current_time_zone(vec![Value::fixnum(0)]).unwrap();
    assert_eq!(
        tz_0,
        Value::list(vec![Value::fixnum(exp_off_0), Value::string(&exp_name_0)])
    );

    // Explicit UTC zone `t` returns `(0 "UTC")` matching GNU `lib/strftime.c:1101-1102`.
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(0), Value::T]).unwrap(),
        Value::list(vec![Value::fixnum(0), Value::string("UTC")])
    );

    let decoded_0 = builtin_decode_time(vec![Value::fixnum(0)]).unwrap();
    let items_0 = list_to_vec(&decoded_0).unwrap();
    assert_eq!(items_0[7], if exp_dst_0 { Value::T } else { Value::NIL });
    assert_eq!(items_0[8], Value::fixnum(exp_off_0));
    assert_eq!(encode_roundtrip_seconds(decoded_0), 0);

    // GH #953 exact reproducer when CI sets `tzutil /s "China Standard Time"`.
    if key_name == "China Standard Time" {
        assert_eq!(
            builtin_current_time_zone(vec![]).unwrap(),
            Value::list(vec![
                Value::fixnum(28_800),
                Value::string("China Standard Time"),
            ])
        );
        assert_eq!(
            builtin_format_time_string(vec![
                Value::string("%Y-%m-%d %H:%M:%S %z %Z"),
                Value::fixnum(0),
            ])
            .unwrap(),
            Value::string("1970-01-01 08:00:00 +0800 China Standard Time")
        );
        assert_eq!(items_0[2], Value::fixnum(8));
        assert_eq!(items_0[3], Value::fixnum(1));
        assert_eq!(items_0[4], Value::fixnum(1));
        assert_eq!(items_0[5], Value::fixnum(1970));
        assert_eq!(items_0[7], Value::NIL);
        assert_eq!(items_0[8], Value::fixnum(28_800));
    }
}

#[test]
fn windows_timefns_system_zone_dst_transitions() {
    crate::test_utils::init_test_tracing();
    let _guard = tz_test_lock();
    let _tz = ScopedProcessTz::set(None);

    let dtzi = win32_dynamic_tzi();
    let key_name = decode_utf16_z(&dtzi.TimeZoneKeyName);

    for instant in [WINTER_2024, SUMMER_2024] {
        let (exp_off, exp_name, exp_dst) = win32_expected_offset_name_dst(&dtzi, instant);
        assert_eq!(
            builtin_current_time_zone(vec![Value::fixnum(instant)]).unwrap(),
            Value::list(vec![Value::fixnum(exp_off), Value::string(&exp_name)])
        );
        let decoded = builtin_decode_time(vec![Value::fixnum(instant)]).unwrap();
        let items = list_to_vec(&decoded).unwrap();
        assert_eq!(items[7], if exp_dst { Value::T } else { Value::NIL });
        assert_eq!(items[8], Value::fixnum(exp_off));
        assert_eq!(encode_roundtrip_seconds(decoded), instant);
    }

    // CI runs a dedicated pass under `tzutil /s "Eastern Standard Time"` to
    // prove real Windows OS DST transitions across winter and summer.
    if key_name == "Eastern Standard Time" {
        assert_eq!(
            builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap(),
            Value::list(vec![
                Value::fixnum(-18_000),
                Value::string("Eastern Standard Time"),
            ])
        );
        assert_eq!(
            builtin_current_time_zone(vec![Value::fixnum(SUMMER_2024)]).unwrap(),
            Value::list(vec![
                Value::fixnum(-14_400),
                Value::string("Eastern Daylight Time"),
            ])
        );
        assert_eq!(
            builtin_format_time_string(vec![
                Value::string("%Y-%m-%d %H:%M:%S %z %Z"),
                Value::fixnum(WINTER_2024),
            ])
            .unwrap(),
            Value::string("2024-01-15 07:00:00 -0500 Eastern Standard Time")
        );
        assert_eq!(
            builtin_format_time_string(vec![
                Value::string("%Y-%m-%d %H:%M:%S %z %Z"),
                Value::fixnum(SUMMER_2024),
            ])
            .unwrap(),
            Value::string("2024-07-15 08:00:00 -0400 Eastern Daylight Time")
        );
    }
}

#[test]
fn windows_timefns_honors_tz_env_cst_minus_8() {
    crate::test_utils::init_test_tracing();
    let _guard = tz_test_lock();
    let _tz = ScopedProcessTz::set(Some("CST-8"));

    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap(),
        Value::list(vec![Value::fixnum(28_800), Value::string("CST")])
    );
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(0)]).unwrap(),
        Value::list(vec![Value::fixnum(28_800), Value::string("CST")])
    );
    assert_eq!(
        builtin_format_time_string(vec![
            Value::string("%Y-%m-%d %H:%M:%S %z %Z"),
            Value::fixnum(0),
        ])
        .unwrap(),
        Value::string("1970-01-01 08:00:00 +0800 CST")
    );
    let decoded = builtin_decode_time(vec![Value::fixnum(WINTER_2024)]).unwrap();
    let items = list_to_vec(&decoded).unwrap();
    assert_eq!(items[2], Value::fixnum(20));
    assert_eq!(items[7], Value::NIL);
    assert_eq!(items[8], Value::fixnum(28_800));
    assert_eq!(encode_roundtrip_seconds(decoded), WINTER_2024);
}

#[test]
fn windows_timefns_honors_tz_env_dst_with_w32_fix_tzset() {
    crate::test_utils::init_test_tracing();
    let _guard = tz_test_lock();
    // Switching from a no-DST OS zone (e.g. UTC or China Standard Time) to
    // `TZ="EST5EDT"` triggers MS UCRT's `_dstbias == 0` bug unless GNU's
    // `w32_fix_tzset()` forces `_dstbias = -3600`.
    let _tz = ScopedProcessTz::set(Some("EST5EDT"));

    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap(),
        Value::list(vec![Value::fixnum(-18_000), Value::string("EST")])
    );
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(SUMMER_2024)]).unwrap(),
        Value::list(vec![Value::fixnum(-14_400), Value::string("EDT")])
    );

    let decoded_winter = builtin_decode_time(vec![Value::fixnum(WINTER_2024)]).unwrap();
    let winter_items = list_to_vec(&decoded_winter).unwrap();
    assert_eq!(winter_items[2], Value::fixnum(7));
    assert_eq!(winter_items[7], Value::NIL);
    assert_eq!(winter_items[8], Value::fixnum(-18_000));
    assert_eq!(encode_roundtrip_seconds(decoded_winter), WINTER_2024);

    let decoded_summer = builtin_decode_time(vec![Value::fixnum(SUMMER_2024)]).unwrap();
    let summer_items = list_to_vec(&decoded_summer).unwrap();
    assert_eq!(summer_items[2], Value::fixnum(8));
    assert_eq!(summer_items[7], Value::T);
    assert_eq!(summer_items[8], Value::fixnum(-14_400));
    assert_eq!(encode_roundtrip_seconds(decoded_summer), SUMMER_2024);

    assert_eq!(
        builtin_format_time_string(vec![
            Value::string("%Y-%m-%d %H:%M:%S %z %Z"),
            Value::fixnum(SUMMER_2024),
        ])
        .unwrap(),
        Value::string("2024-07-15 08:00:00 -0400 EDT")
    );

    // Epoch 0 in EST5EDT falls on 1969-12-31 19:00:00 (rejected by UCRT
    // `_localtime64_s` with EINVAL); verify the `_get_timezone` fallback.
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(0)]).unwrap(),
        Value::list(vec![Value::fixnum(-18_000), Value::string("EST")])
    );
    let decoded_0 = builtin_decode_time(vec![Value::fixnum(0)]).unwrap();
    let items_0 = list_to_vec(&decoded_0).unwrap();
    assert_eq!(items_0[5], Value::fixnum(1969));
    assert_eq!(items_0[4], Value::fixnum(12));
    assert_eq!(items_0[3], Value::fixnum(31));
    assert_eq!(items_0[2], Value::fixnum(19));
    assert_eq!(items_0[8], Value::fixnum(-18_000));
}

#[test]
fn windows_timefns_set_time_zone_rule_and_wall() {
    crate::test_utils::init_test_tracing();
    let _guard = tz_test_lock();
    let _tz = ScopedProcessTz::set(None);

    let wall_tz = builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap();

    builtin_set_time_zone_rule(vec![Value::string("CST-8")]).unwrap();
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap(),
        Value::list(vec![Value::fixnum(28_800), Value::string("CST")])
    );
    assert_eq!(
        builtin_format_time_string(vec![Value::string("%z %Z"), Value::fixnum(WINTER_2024),])
            .unwrap(),
        Value::string("+0800 CST")
    );

    builtin_set_time_zone_rule(vec![Value::string("EST5EDT")]).unwrap();
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap(),
        Value::list(vec![Value::fixnum(-18_000), Value::string("EST")])
    );
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(SUMMER_2024)]).unwrap(),
        Value::list(vec![Value::fixnum(-14_400), Value::string("EDT")])
    );

    // Explicit `'wall` ignores the active `set-time-zone-rule`.
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024), Value::symbol("wall")]).unwrap(),
        wall_tz
    );

    // `(set-time-zone-rule t)` switches to UTC.
    builtin_set_time_zone_rule(vec![Value::T]).unwrap();
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap(),
        Value::list(vec![Value::fixnum(0), Value::string("UTC")])
    );

    // `(set-time-zone-rule nil)` restores system wall-clock time.
    builtin_set_time_zone_rule(vec![Value::NIL]).unwrap();
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap(),
        wall_tz
    );

    // Even with ambient `TZ="EST5EDT"` in the process environment, `'wall` and
    // `(set-time-zone-rule nil)` use system wall-clock time (GNU `src/timefns.c:259, 1982`).
    drop(_tz);
    let _tz_ambient = ScopedProcessTz::set(Some("EST5EDT"));
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap(),
        Value::list(vec![Value::fixnum(-18_000), Value::string("EST")])
    );
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024), Value::symbol("wall")]).unwrap(),
        wall_tz
    );
    builtin_set_time_zone_rule(vec![Value::NIL]).unwrap();
    assert_eq!(
        builtin_current_time_zone(vec![Value::fixnum(WINTER_2024)]).unwrap(),
        wall_tz
    );
}
