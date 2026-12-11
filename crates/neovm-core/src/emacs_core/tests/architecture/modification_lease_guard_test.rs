//! The coding buffer insert goes through `ModificationLease`, and overlay
//! modification-hooks are invoked with the fetched change bounds.

use std::path::PathBuf;

#[test]
fn coding_insert_uses_the_modification_lease() {
    let encoding = read_repo("neovm-text/src/encoding.rs");
    let function = function_body(&encoding, "insert_coding_result");
    assert!(
        function.contains("ModificationLease::insert_coding_gap"),
        "insert_coding_result must take ModificationLease"
    );
    assert!(
        !function.contains("insert_lisp_string_into_buffer")
            && !function.contains("insert_lisp_string_with_change_hooks_in_buffer"),
        "insert_coding_result rejects a raw or Finsert-shaped inserter"
    );
}

#[test]
fn before_change_hands_fetched_bounds_to_overlay_hooks() {
    let editfns = read_repo("neovm-edit/src/emacs_core/editing/editfns/mod.rs");
    let function = function_body(&editfns, "run_before_change_hooks");
    assert!(
        function.contains("fetch_start") && function.contains("fetch_end"),
        "before-change must fetch the change markers for overlay hooks"
    );
    let call = function
        .find("run_recorded_overlay_change_hooks")
        .and_then(|start| {
            function[start..]
                .find(';')
                .map(|end| &function[start..start + end])
        });
    let call = call.expect("overlay hook call");
    assert!(
        call.contains("fetch_start") && call.contains("fetch_end"),
        "overlay modification-hooks must receive fetch_start and fetch_end, got {call}"
    );
    assert!(
        editfns.contains("struct ModificationLease"),
        "the modification lease type is missing"
    );
}

fn read_repo(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn function_body<'a>(source: &'a str, name: &str) -> &'a str {
    let marker = format!("fn {name}");
    let start = source
        .find(&marker)
        .unwrap_or_else(|| panic!("missing {name}"));
    let after = &source[start + marker.len()..];
    let brace = after
        .find('{')
        .unwrap_or_else(|| panic!("{name} has no body"));
    let mut depth = 0;
    for (index, ch) in after[brace..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &after[brace..brace + index + 1];
                }
            }
            _ => {}
        }
    }
    panic!("{name} body did not close");
}
