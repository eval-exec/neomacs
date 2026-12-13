#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! GNU print.c:1193-1209, 1222-1284: validated domains and readable output.

use crate::emacs_core::print::{
    FloatNotation, FloatOutputFormat, FloatPrecision, format_float_with_output_format,
};
use neovm_value::value::Value;
use std::path::PathBuf;

#[test]
fn validated_float_format_rejects_overflowing_or_malformed_domains() {
    crate::test_utils::init_test_tracing();
    for notation in ["e", "f", "g"] {
        assert!(FloatOutputFormat::try_from(Value::string(format!("%.15{notation}"))).is_ok());
        assert!(FloatOutputFormat::try_from(Value::string(format!("%.16{notation}"))).is_err());
    }
    let huge_precision = format!("%.{}g", "9".repeat(4096));
    let padded_overflow = format!("%.{}16g", "0".repeat(4096));
    for malformed in [
        huge_precision.as_str(),
        padded_overflow.as_str(),
        "%g",
        "%.0g",
        "%.0e",
        "%.3G",
        "%.3g trailing",
    ] {
        assert!(
            FloatOutputFormat::try_from(Value::string(malformed)).is_err(),
            "{malformed}"
        );
    }
    assert!(FloatOutputFormat::try_from(Value::NIL).is_err());
    let omitted = FloatOutputFormat::try_from(Value::string("%.f")).expect("omitted precision");
    let zero = FloatOutputFormat::try_from(Value::string("%.0f")).expect("explicit zero");
    assert_eq!(omitted.precision_for_test(), FloatPrecision::Omitted);
    assert_eq!(zero.precision_for_test(), FloatPrecision::Explicit(0));
    assert_eq!(omitted.notation_for_test(), FloatNotation::Fixed);
}

const PROGRAM: &str = r#"(mapcar
  (lambda (spec)
    (let ((float-output-format spec))
      (list spec (mapcar #'number-to-string '(1.5 -0.0 1.0e+INF -1.0e+INF 0.0e+NaN)))))
  '("%.f" "%.0f" "%.g" "%.3e" "%.99999999999999999g" "%.00000000000000000000003g"))"#;

fn gnu_expected(test_spawn: &crate::test_utils::CanonicalTestSpawn) -> String {
    if std::env::var("UPDATE_EXPECT").as_deref() != Ok("1") {
        return include_str!("float_format_units.expect").to_owned();
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let input = test_spawn.tmpdir().join(
        ::neomacs_test_env::RelativeTestPath::new(format!(
            "float-format-units-{}.el",
            std::process::id()
        ))
        .expect("relative test fixture path"),
    );
    std::fs::write(&input, format!("(prin1 {PROGRAM})\n")).expect("GNU probe");
    let mut command = test_spawn.gnu_probe_command();
    let output = command
        .args(["-Q", "--batch", "-l"])
        .arg(input)
        .output()
        .expect("GNU oracle");
    assert!(
        output.status.success(),
        "GNU: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = String::from_utf8(output.stdout).expect("GNU output");
    std::fs::write(
        root.join(
            "src/emacs_core/tests/moved_eval/emacs_core/lisp/print/tests/float_format_units.expect",
        ),
        &expected,
    )
    .expect("refresh");
    expected
}

#[test]
fn finite_and_nonfinite_format_boundaries_match_saved_gnu() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new(
        "finite_and_nonfinite_format_boundaries_match_saved_gnu",
    );
    crate::test_utils::init_test_tracing();
    let expected = gnu_expected(&test_spawn);
    let mut context = crate::test_utils::new_context();
    let rows = context
        .eval_str(&format!("(quote {expected})"))
        .expect("GNU fixture");
    let values = [1.5, -0.0, f64::INFINITY, f64::NEG_INFINITY, f64::NAN];
    for row in neovm_value::value::list_to_vec(&rows).expect("rows") {
        let fields = neovm_value::value::list_to_vec(&row).expect("row");
        let outputs = neovm_value::value::list_to_vec(&fields[1]).expect("outputs");
        assert_eq!(outputs.len(), values.len());
        for (value, expected) in values.into_iter().zip(outputs) {
            assert_eq!(
                format_float_with_output_format(value, Some(fields[0])),
                expected
                    .as_lisp_string()
                    .expect("GNU string")
                    .as_utf8_str()
                    .expect("ASCII")
            );
        }
    }
}
