//! Compile-time proof that cursor content identity and placement cannot be
//! forged from render-cell identity or mutated outside the validated plan.

#[test]
fn cursor_seam_compile_contracts() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/cursor_seam_pass/*.rs");
    cases.compile_fail("tests/cursor_seam_ui/*.rs");
}
