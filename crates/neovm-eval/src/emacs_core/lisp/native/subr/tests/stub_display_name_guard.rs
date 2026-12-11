//! A `stubs.rs` Lisp name must belong to the eval layer.
//!
//! GitHub #971 was a constant stub answering a name whose live reader lives
//! in another layer. `canonical_subr_names.tsv` is the layer table. A name
//! in `stubs.rs` whose row is not `eval` fails, including core and display.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[test]
fn stubs_only_carry_eval_layer_names() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let stubs = fs::read_to_string(root.join("src/emacs_core/lisp/native/builtins/stubs.rs"))
        .expect("read stubs.rs");
    let tsv = fs::read_to_string(root.join("src/canonical_subr_names.tsv"))
        .expect("read canonical_subr_names.tsv");

    let stub_names = lisp_names_in_expect_calls(&stubs);
    let layers = layers_in_tsv(&tsv);
    assert!(!stub_names.is_empty(), "stubs.rs scanner saw no Lisp names");
    assert!(!layers.is_empty(), "canonical_subr_names.tsv has no rows");
    assert_eq!(
        layers.get("neomacs-frame-edges").map(String::as_str),
        Some("display"),
        "tsv anchor neomacs-frame-edges"
    );
    assert_eq!(
        layers.get("describe-buffer-bindings").map(String::as_str),
        Some("core"),
        "tsv anchor describe-buffer-bindings"
    );
    assert!(
        stub_names.contains("frame-windows-min-size"),
        "stubs.rs anchor frame-windows-min-size"
    );
    assert_eq!(
        layers.get("frame-windows-min-size").map(String::as_str),
        Some("eval"),
        "frame-windows-min-size stays an eval placeholder"
    );

    let overlap = non_eval_stub_names(&stub_names, &layers);
    assert!(
        overlap.is_empty(),
        "stubs.rs names whose tsv layer is not eval: {overlap:?}"
    );

    let synthetic_stubs =
        lisp_names_in_expect_calls(r#"expect_args("set-mouse-pixel-position", &args, 3)?;"#);
    assert!(
        synthetic_stubs.contains("set-mouse-pixel-position"),
        "stubs scanner missed a negative row"
    );
    let synthetic_layers = layers_in_tsv("set-mouse-pixel-position\t3\t3\tcore\talways\n");
    assert_eq!(
        synthetic_layers
            .get("set-mouse-pixel-position")
            .map(String::as_str),
        Some("core"),
        "tsv scanner missed a negative row"
    );
    assert_eq!(
        non_eval_stub_names(&synthetic_stubs, &synthetic_layers),
        vec!["set-mouse-pixel-position".to_string()]
    );
}

fn non_eval_stub_names(stubs: &BTreeSet<String>, layers: &BTreeMap<String, String>) -> Vec<String> {
    stubs
        .iter()
        .filter(|name| layers.get(*name).is_some_and(|layer| layer != "eval"))
        .cloned()
        .collect()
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

fn layers_in_tsv(source: &str) -> BTreeMap<String, String> {
    let mut layers = BTreeMap::new();
    for line in source.lines() {
        if line.is_empty() || line.starts_with("name\t") {
            continue;
        }
        let mut columns = line.split('\t');
        let Some(name) = columns.next() else {
            continue;
        };
        let Some(layer) = columns.nth(2) else {
            continue;
        };
        layers.insert(name.to_string(), layer.to_string());
    }
    layers
}

fn quoted_name(source: &str) -> Option<String> {
    let source = source.trim_start();
    let body = source.strip_prefix('"')?;
    let end = body.find('"')?;
    Some(body[..end].to_string())
}
