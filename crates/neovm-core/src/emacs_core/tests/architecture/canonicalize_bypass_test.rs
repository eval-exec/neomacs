//! The canonicalize guard must catch every bypass class, not only direct calls.
//!
//! These snippets are the forms a call-only visitor misses: function pointers,
//! renamed imports, and macro bodies. The finder lives in the sibling guard
//! module so reverting that file keeps this test compiling.

use super::architecture_canonicalize_host_path_guard_test::raw_canonicalize_violations;

#[test]
fn reference_syn_source_guard_bypass_classes() {
    let caught = [
        (
            "direct call",
            "fn f(p: &std::path::Path) { let _ = std::fs::canonicalize(p); }",
        ),
        (
            "method call",
            "fn f(p: &std::path::Path) { let _ = p.canonicalize(); }",
        ),
        (
            "ufcs",
            "fn f(p: &std::path::Path) { let _ = std::path::Path::canonicalize(p); }",
        ),
        (
            "fn pointer via map",
            "fn f(p: Option<&std::path::Path>) { let _ = p.map(std::fs::canonicalize); }",
        ),
        (
            "path fn pointer via map",
            "fn f(p: Option<&std::path::Path>) { let _ = p.map(std::path::Path::canonicalize); }",
        ),
        (
            "renamed import",
            "use std::fs::canonicalize as c; fn f(p: &std::path::Path) { let _ = c(p); }",
        ),
        (
            "format macro body",
            "fn f(p: &std::path::Path) { let _ = format!(\"{:?}\", p.canonicalize()); }",
        ),
        (
            "matches macro body",
            "fn f(p: &std::path::Path) { let _ = matches!(std::fs::canonicalize(p), Ok(_)); }",
        ),
        (
            "let binding",
            "fn f(p: &std::path::Path) { let g = std::fs::canonicalize; let _ = g(p); }",
        ),
        (
            "raw function path",
            "fn f(p: &std::path::Path) { let _ = std::fs::r#canonicalize(p); }",
        ),
        (
            "raw method call",
            "fn f(p: &std::path::Path) { let _ = p.r#canonicalize(); }",
        ),
        (
            "raw renamed import",
            "use std::fs::r#canonicalize as c; fn f(p: &std::path::Path) { let _ = c(p); }",
        ),
    ];
    assert_eq!(
        caught.len(),
        12,
        "nine bypass classes plus three raw-ident forms"
    );

    let mut missed = Vec::new();
    for (name, source) in caught {
        let hits = raw_canonicalize_violations(source)
            .unwrap_or_else(|error| panic!("parse {name}: {error}"));
        if hits.is_empty() {
            missed.push(name);
        }
    }
    assert!(
        missed.is_empty(),
        "finder missed canonicalize bypass classes: {missed:?}"
    );

    // A different ident that merely contains the letters must stay legal.
    for source in [
        "fn f(p: &std::path::Path) { let _ = canonicalize_host_path(p); }",
        "fn f(p: &std::path::Path) { let _ = p.canonicalize_or_self(); }",
    ] {
        let hits = raw_canonicalize_violations(source).expect("parse allowed ident");
        assert!(
            hits.is_empty(),
            "finder flagged a different ident in `{source}`: {hits:?}"
        );
    }
}
