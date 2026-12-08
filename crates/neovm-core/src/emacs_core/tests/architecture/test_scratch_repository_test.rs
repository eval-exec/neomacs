//! Enable this full-tree assertion only when the staged migrations are complete.
use super::architecture_production_source_roots::workspace_root;
use super::architecture_test_scratch_guard_test::{
    scan_workspace, scan_workspace_with_seeded_sources,
};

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

#[test]
fn test_scratch_repository_scan_catches_seeded_unowned_temp_write() {
    const SEEDED_FILE: &str = "crates/neovm-core/tests/seeded_unowned_scratch_control.rs";
    const SEEDED_SOURCE: &str = r#"
        #[test]
        fn seeded_unowned_temp_write() {
            let path = std::env::temp_dir().join("seeded-control-leak");
            std::fs::write(&path, b"unowned").unwrap();
        }
    "#;
    let report =
        scan_workspace_with_seeded_sources(&workspace_root(), &[(SEEDED_FILE, SEEDED_SOURCE)])
            .expect("scan repository with seeded unowned temp write");
    assert!(
        report
            .findings
            .iter()
            .any(|hit| hit.file == SEEDED_FILE && hit.function == "seeded_unowned_temp_write"),
        "expected seeded unowned temp-path write to be flagged, got: {:?}",
        report.findings
    );
}
