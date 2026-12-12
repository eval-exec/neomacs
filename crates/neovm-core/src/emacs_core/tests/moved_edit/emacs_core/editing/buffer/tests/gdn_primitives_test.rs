#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! GNU-backed buffer primitive regressions. Refresh cached expectations only
//! from GNU with UPDATE_EXPECT=1; conditions are ordinary Lisp result lists.

use crate::test_utils::runtime_startup_eval_one;

#[test]
fn gdn_buf14() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new("gdn_buf14");
    let form = include_str!("gdn_primitives_cases/buf14.el");
    let expected = gnu_fixture(
        &test_spawn,
        "buf14",
        form,
        include_str!("gdn_primitives_cases/buf14.expect"),
    );
    assert_eq!(runtime_startup_eval_one(form), expected);
}

#[test]
fn gdn_buf15() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new("gdn_buf15");
    let form = include_str!("gdn_primitives_cases/buf15.el");
    let expected = gnu_fixture(
        &test_spawn,
        "buf15",
        form,
        include_str!("gdn_primitives_cases/buf15.expect"),
    );
    assert_eq!(runtime_startup_eval_one(form), expected);
}

#[test]
fn gdn_buf16() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new("gdn_buf16");
    let form = include_str!("gdn_primitives_cases/buf16.el");
    let expected = gnu_fixture(
        &test_spawn,
        "buf16",
        form,
        include_str!("gdn_primitives_cases/buf16.expect"),
    );
    assert_eq!(runtime_startup_eval_one(form), expected);
}

#[test]
fn gdn_buf17() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new("gdn_buf17");
    let form = include_str!("gdn_primitives_cases/buf17.el");
    let expected = gnu_fixture(
        &test_spawn,
        "buf17",
        form,
        include_str!("gdn_primitives_cases/buf17.expect"),
    );
    assert_eq!(runtime_startup_eval_one(form), expected);
}

#[test]
fn gdn_buf18() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new("gdn_buf18");
    let form = include_str!("gdn_primitives_cases/buf18.el");
    let expected = gnu_fixture(
        &test_spawn,
        "buf18",
        form,
        include_str!("gdn_primitives_cases/buf18.expect"),
    );
    assert_eq!(runtime_startup_eval_one(form), expected);
}

#[test]
fn gdn_buf19() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new("gdn_buf19");
    let form = include_str!("gdn_primitives_cases/buf19.el");
    let expected = gnu_fixture(
        &test_spawn,
        "buf19",
        form,
        include_str!("gdn_primitives_cases/buf19.expect"),
    );
    assert_eq!(runtime_startup_eval_one(form), expected);
}

#[test]
fn gdn_buf20() {
    let test_spawn = crate::test_utils::CanonicalTestSpawn::new("gdn_buf20");
    let form = include_str!("gdn_primitives_cases/buf20.el");
    let expected = gnu_fixture(
        &test_spawn,
        "buf20",
        form,
        include_str!("gdn_primitives_cases/buf20.expect"),
    );
    assert_eq!(runtime_startup_eval_one(form), expected);
}

fn gnu_fixture(
    test_spawn: &crate::test_utils::CanonicalTestSpawn,
    case: &str,
    form: &str,
    cached: &str,
) -> String {
    if std::env::var("UPDATE_EXPECT").as_deref() != Ok("1") {
        return cached.trim_end().to_owned();
    }
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = test_spawn.tmpdir().join(format!(
        "gdn-primitives-fixture-{case}-{}.el",
        std::process::id()
    ));
    std::fs::write(&script, format!("(prin1 {form})\n")).expect("GNU fixture input");
    // Campaign refreshes provide the PID/memory sandbox; the helper also works
    // in ordinary checkouts that do not contain the campaign tooling.
    let mut command = test_spawn.gnu_probe_command();
    let output = command
        .args(["-Q", "--batch", "-l"])
        .arg(script)
        .output()
        .expect("GNU oracle");
    assert!(
        output.status.success(),
        "GNU {case}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let transcript = format!(
        "OK {}",
        String::from_utf8(output.stdout)
            .expect("GNU UTF-8")
            .trim_end()
    );
    std::fs::write(
        root.join("src/emacs_core/editing/buffer/tests/gdn_primitives_cases")
            .join(format!("{case}.expect")),
        format!("{transcript}\n"),
    )
    .expect("GNU fixture output");
    transcript
}
