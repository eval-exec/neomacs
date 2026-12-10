//! A `stubs.rs` Lisp name must not also be a subr display registers.
//!
//! GitHub #971 was a constant stub answering a name whose live reader lives
//! in display. The constant bodies are gone. This scan fails if a later edit
//! puts the same name on both sides.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

#[test]
fn stubs_do_not_share_lisp_names_with_display_subrs() {
    let eval_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let stubs = fs::read_to_string(eval_root.join("src/emacs_core/lisp/native/builtins/stubs.rs"))
        .expect("read stubs.rs");
    let display_root = eval_root.join("../neovm-display/src/emacs_core/display");
    let mut display_src = String::new();
    collect_production_rs(&display_root, &mut display_src);

    let stub_names = lisp_names_in_expect_calls(&stubs);
    let display_names = lisp_names_in_subr_specs(&display_src);
    let overlap: Vec<_> = stub_names.intersection(&display_names).cloned().collect();
    assert!(
        overlap.is_empty(),
        "stubs.rs shares a Lisp name with a display subr: {overlap:?}"
    );

    let synthetic_stubs = lisp_names_in_expect_calls(r#"expect_args("frame-edges", &args, 0)?;"#);
    let synthetic_display = lisp_names_in_subr_specs(r#"SubrSpec::fixed0("frame-edges","#);
    assert!(
        synthetic_stubs.contains("frame-edges") && synthetic_display.contains("frame-edges"),
        "the scanner must see a name that both sides register"
    );
}

fn collect_production_rs(dir: &Path, out: &mut String) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|error| panic!("dir entry: {error}"));
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "tests") {
                continue;
            }
            collect_production_rs(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let text = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            out.push_str(&text);
            out.push('\n');
        }
    }
}

fn lisp_names_in_expect_calls(source: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for marker in [
        "expect_args(",
        "expect_args_range(",
        "expect_max_args(",
        "expect_min_args(",
    ] {
        let mut rest = source;
        while let Some(index) = rest.find(marker) {
            rest = &rest[index + marker.len()..];
            if let Some(name) = quoted_name(rest) {
                names.insert(name);
            }
        }
    }
    names
}

fn lisp_names_in_subr_specs(source: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let marker = "SubrSpec::";
    let mut rest = source;
    while let Some(index) = rest.find(marker) {
        rest = &rest[index + marker.len()..];
        let Some(paren) = rest.find('(') else {
            break;
        };
        let after = &rest[paren + 1..];
        if let Some(name) = quoted_name(after) {
            names.insert(name);
        }
        rest = after;
    }
    names
}

fn quoted_name(source: &str) -> Option<String> {
    let source = source.trim_start();
    let body = source.strip_prefix('"')?;
    let end = body.find('"')?;
    Some(body[..end].to_string())
}
