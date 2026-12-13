#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use super::*;
use crate::emacs_core::format_time_entries::builtin_format_time_string_in_context;
use neovm_value::value::Value;
/// GNU 31.1's answer to FORM, saved as `tsb-NAME.expect` beside this file.
///
/// `UPDATE_EXPECT=1` refreshes the fixture from the GNU binary in `EMACS`
/// (default: the workspace oracle resolver), run through the campaign's Lisp sandbox.
fn gnu_expectation(
    test_spawn: &crate::test_utils::CanonicalTestSpawn,
    name: &str,
    form: &str,
) -> String {
    gnu_expectation_with_suffix(test_spawn, name, form, "")
}

/// Like [`gnu_expectation`], recorded in a file suffixed for the host's C
/// library TZ rules.
///
/// An explicit ZONE reaches libc `tzalloc` (src/timefns.c:240,306-314) and
/// the C library's POSIX TZ parsing decides the answer; see
/// `platform_facts::PosixTzSemantics`.  Tests whose form is ZONE-explicit and
/// whose answer differs read the matching recording; every other boundary
/// test keeps the single shared file.
fn gnu_expectation_for_platform(
    test_spawn: &crate::test_utils::CanonicalTestSpawn,
    name: &str,
    form: &str,
) -> String {
    let suffix = match crate::emacs_core::platform_facts::POSIX_TZ_SEMANTICS {
        crate::emacs_core::platform_facts::PosixTzSemantics::Glibc => "",
        crate::emacs_core::platform_facts::PosixTzSemantics::Darwin => ".darwin",
    };
    gnu_expectation_with_suffix(test_spawn, name, form, suffix)
}

fn gnu_expectation_with_suffix(
    test_spawn: &crate::test_utils::CanonicalTestSpawn,
    name: &str,
    form: &str,
    suffix: &str,
) -> String {
    // The GNU recordings moved with the system layer into neovm-system; the
    // test-owned boundary recordings stayed beside the moved test.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let file = format!("tsb-{name}{suffix}.expect");
    let moved = root
        .join("../neovm-system/src/emacs_core/system/timefns/tests")
        .join(&file);
    let path = if moved.is_file() {
        moved
    } else {
        root.join("src/emacs_core/tests/moved_system/emacs_core/system/timefns/tests")
            .join(&file)
    };
    if std::env::var("UPDATE_EXPECT").as_deref() == Ok("1") {
        let output = test_spawn
            .gnu_refresh_command()
            .args(["-Q", "--batch", "--eval"])
            .arg(format!("(prin1 {form})"))
            .output()
            .expect("start the GNU oracle");
        assert!(
            output.status.success(),
            "GNU oracle: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::write(&path, &output.stdout).unwrap();
    }
    std::fs::read_to_string(path).unwrap().trim().to_owned()
}

#[test]
fn nul_time_zone_matches_gnu() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new("nul_time_zone_matches_gnu");
    let mut _ctx = crate::test_utils::new_context();
    let expected = gnu_expectation(
        &test_spawn,
        "nul-time-zone",
        r#"(list (decode-time 0 "UTC\0junk") (format-time-string "%Z %H" 0 "EST5\0x") (current-time-zone 0 "JST-9\0") (decode-time 0 '(3600 "AB\0C")) (encode-time 0 0 0 1 1 1970 "UTC\0junk") (current-time-string 0 "UTC\0junk"))"#,
    );
    let _lock = tz_test_lock();
    reset_tz_rule();
    let zero = Value::fixnum(0);
    let values = vec![
        builtin_decode_time(vec![zero, Value::string("UTC\0junk")]).unwrap(),
        builtin_format_time_string_in_context(
            &mut _ctx,
            vec![Value::string("%Z %H"), zero, Value::string("EST5\0x")],
        )
        .unwrap(),
        builtin_current_time_zone_in_context(&mut _ctx, vec![zero, Value::string("JST-9\0")])
            .unwrap(),
        builtin_decode_time(vec![
            zero,
            Value::list(vec![Value::fixnum(3600), Value::string("AB\0C")]),
        ])
        .unwrap(),
        builtin_encode_time(vec![
            zero,
            zero,
            zero,
            Value::fixnum(1),
            Value::fixnum(1),
            Value::fixnum(1970),
            Value::string("UTC\0junk"),
        ])
        .unwrap(),
        builtin_current_time_string(vec![zero, Value::string("UTC\0junk")]).unwrap(),
    ];
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&Value::list(values)),
        expected
    );
}

#[test]
fn calendar_field_overflow_matches_gnu() {
    let test_spawn =
        crate::test_utils::CanonicalTestSpawn::new("calendar_field_overflow_matches_gnu");
    let mut _ctx = crate::test_utils::new_context();
    let expected = gnu_expectation(
        &test_spawn,
        "calendar-field-overflow",
        r#"(condition-case e (encode-time 0 0 0 4294967297 1 2000 t) (error e))"#,
    );
    let _lock = tz_test_lock();
    reset_tz_rule();
    let args = vec![
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(4_294_967_297),
        Value::fixnum(1),
        Value::fixnum(2000),
        Value::T,
    ];
    assert_eq!(condition_case_print(builtin_encode_time(args)), expected);
}

#[test]
fn legacy_time_seconds_overflow_matches_gnu() {
    let test_spawn =
        crate::test_utils::CanonicalTestSpawn::new("legacy_time_seconds_overflow_matches_gnu");
    let mut _ctx = crate::test_utils::new_context();
    let expected = gnu_expectation(
        &test_spawn,
        "legacy-time-overflow",
        r#"(condition-case e (decode-time '(2305843009213693951 0) t) (error e))"#,
    );
    let _lock = tz_test_lock();
    reset_tz_rule();
    assert_eq!(
        condition_case_print(builtin_decode_time(vec![
            Value::list(vec![
                Value::fixnum(2_305_843_009_213_693_951),
                Value::fixnum(0)
            ]),
            Value::T
        ])),
        expected
    );
}

#[test]
fn encode_time_clamps_numeric_zone_like_gnu() {
    let test_spawn =
        crate::test_utils::CanonicalTestSpawn::new("encode_time_clamps_numeric_zone_like_gnu");
    let mut _ctx = crate::test_utils::new_context();
    let expected = gnu_expectation_for_platform(
        &test_spawn,
        "encode-numeric-zone",
        "(list (encode-time 0 0 0 1 1 2000 most-positive-fixnum) (encode-time 0 0 0 1 1 2000 most-negative-fixnum))",
    );
    let _lock = tz_test_lock();
    reset_tz_rule();
    let values = [2_305_843_009_213_693_951, -2_305_843_009_213_693_952].map(|zone| {
        builtin_encode_time(vec![
            Value::fixnum(0),
            Value::fixnum(0),
            Value::fixnum(0),
            Value::fixnum(1),
            Value::fixnum(1),
            Value::fixnum(2000),
            Value::fixnum(zone),
        ])
        .unwrap()
    });
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&Value::list(values.to_vec())),
        expected
    );
}

#[cfg(unix)]
#[test]
fn encode_time_extreme_year_matches_gnu_without_hanging() {
    crate::test_utils::init_test_tracing();
    // Fixture refreshed by standalone sandboxed GNU, avoiding a nested scope
    // or an oracle subprocess inheriting the test-local CPU soft limit.
    let expected = include_str!("tsb-calendar-year-overflow.expect").trim();
    let _lock = tz_test_lock();
    reset_tz_rule();
    let args = vec![Value::list(vec![
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(1),
        Value::fixnum(1),
        Value::fixnum(1_i64 << 40),
    ])];
    let _cpu_limit = super::cpu_soft_limit::CpuSoftLimit::two_more_seconds()
        .expect("bound only this isolated nextest test process");
    assert_eq!(condition_case_print(builtin_encode_time(args)), expected);
}

#[cfg(unix)]
#[test]
fn encode_time_extreme_month_matches_gnu_without_hanging() {
    crate::test_utils::init_test_tracing();
    let expected = include_str!("tsb-calendar-month-overflow.expect").trim();
    let _lock = tz_test_lock();
    reset_tz_rule();
    let args = vec![Value::list(vec![
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(1),
        Value::fixnum(1_i64 << 40),
        Value::fixnum(2000),
    ])];
    let _cpu_limit = super::cpu_soft_limit::CpuSoftLimit::two_more_seconds()
        .expect("bound only this isolated nextest test process");
    assert_eq!(condition_case_print(builtin_encode_time(args)), expected);
}
