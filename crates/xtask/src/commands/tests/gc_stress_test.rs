use super::*;

#[test]
fn default_gc_stress_uses_the_fast_test_runtime() {
    let options = parse(Path::new("/repo"), std::iter::empty()).unwrap();
    assert_eq!(
        options.editor,
        Path::new("/repo/target/release-fast/neomacs")
    );
    assert!(usage_text().contains("target/release-fast/neomacs"));
}

#[test]
fn explicit_gc_stress_editor_can_select_the_shipping_binary() {
    let options = parse(
        Path::new("/repo"),
        ["--editor", "/shipping/target/release/neomacs"].map(OsString::from),
    )
    .unwrap();
    assert_eq!(
        options.editor,
        Path::new("/shipping/target/release/neomacs")
    );
}
