//! Enable this full-tree assertion only when the staged migrations are complete.
use super::architecture_production_source_roots::workspace_root;
use super::architecture_test_scratch_guard_test::scan_workspace;

#[test]
fn test_scratch_creators_retain_an_owned_directory_guard() {
    let report = scan_workspace(&workspace_root()).expect("scan test scratch creators");
    let examples = report
        .findings
        .iter()
        .map(|hit| format!("{}:{} {}: {}", hit.file, hit.line, hit.function, hit.reason))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        report.findings.is_empty(),
        "{} unowned scratch findings across {} files / {} functions:\n{}\nUse neomacs_test_env::TestScratchDir (or DiagnosticScratchDir for explicit persistent diagnostics).",
        report.findings.len(),
        report.files,
        report.functions,
        examples
    );
}
