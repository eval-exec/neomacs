use super::*;

#[test]
fn default_gc_stress_uses_the_release_runtime() {
    let options = parse(Path::new("/repo"), std::iter::empty()).unwrap();
    assert_eq!(
        options.editor,
        neomacs_test_env::default_neomacs_binary_path(Path::new("/repo"))
    );
    assert!(usage_text().contains("target/release/neomacs"));
}

#[test]
fn explicit_gc_stress_editor_can_select_an_override_binary() {
    let options = parse(
        Path::new("/repo"),
        ["--editor", "/custom/target/release-fast/neomacs"].map(OsString::from),
    )
    .unwrap();
    assert_eq!(
        options.editor,
        Path::new("/custom/target/release-fast/neomacs")
    );
}
