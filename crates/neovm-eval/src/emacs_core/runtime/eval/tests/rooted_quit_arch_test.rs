//! Source scan for the continuable-quit rooting contract.
//!
//! This module uses only the standard library. It stays mounted from
//! `attention.rs`, which otherwise matches the pre-fix tree, so a red
//! run can revert the implementation and still compile this scan.

fn source(relative: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

/// Body of `fn name`, skipping braces that sit in comments or strings.
fn function_body(src: &str, name: &str) -> String {
    let marker = format!("fn {name}");
    let start = src
        .find(&marker)
        .unwrap_or_else(|| panic!("missing {name}"));
    let bytes = src.as_bytes();
    let mut i = start;
    while i < bytes.len() && bytes[i] != b'{' {
        i += 1;
    }
    assert!(i < bytes.len(), "{name} has no body");
    let mut depth = 0i32;
    let chars: Vec<char> = src[i..].chars().collect();
    let mut k = 0;
    while k < chars.len() {
        let ch = chars[k];
        if ch == '/' && chars.get(k + 1) == Some(&'/') {
            k += 2;
            while k < chars.len() && chars[k] != '\n' {
                k += 1;
            }
            continue;
        }
        if ch == '/' && chars.get(k + 1) == Some(&'*') {
            k += 2;
            let mut nest = 1;
            while k < chars.len() && nest > 0 {
                if chars[k] == '/' && chars.get(k + 1) == Some(&'*') {
                    nest += 1;
                    k += 2;
                    continue;
                }
                if chars[k] == '*' && chars.get(k + 1) == Some(&'/') {
                    nest -= 1;
                    k += 2;
                    continue;
                }
                k += 1;
            }
            continue;
        }
        if ch == '"' {
            k += 1;
            while k < chars.len() && chars[k] != '"' {
                if chars[k] == '\\' {
                    k += 2;
                    continue;
                }
                k += 1;
            }
            k += 1;
            continue;
        }
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                return chars[0..=k].iter().collect();
            }
        }
        k += 1;
    }
    panic!("{name} body did not close");
}

/// The five GC-free shims poll with `gc_free_quit_poll` only. Continuable
/// quit is constructed in `command_loop`. `PollDue::into_next` and
/// `signal_continuable` are gone.
#[test]
fn gc_free_shims_do_not_call_maybe_quit_and_only_command_loop_consumes_continuable_quit() {
    let dispatch = source("src/emacs_core/runtime/jit/compile/dispatch.rs");
    for name in [
        "neovm_jit_pred_spec",
        "neovm_jit_fboundp_spec",
        "neovm_jit_eq_incl_props_spec",
        "neovm_jit_arith_spec",
        "subr_spec_call_reference",
    ] {
        let body = function_body(&dispatch, name);
        assert!(
            !body.contains(".maybe_quit("),
            "{name} calls maybe_quit; a GC-free shim must use gc_free_quit_poll"
        );
        assert!(body.contains("gc_free_quit_poll"), "{name} does not poll");
    }

    let poll = source("src/emacs_core/runtime/eval/poll_due.rs");
    let dispatching = function_body(&poll, "poll_quit_dispatching");
    assert!(
        dispatching.contains(".maybe_quit("),
        "poll_quit_dispatching must keep calling maybe_quit"
    );

    let value_poll = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../neovm-value/src/poll_due.rs"),
    )
    .expect("value poll_due");
    assert!(
        !value_poll.contains("fn into_next"),
        "PollDue::into_next must stay deleted"
    );

    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates = manifest.parent().expect("crates dir");
    let mut stack = vec![crates.to_path_buf()];
    let mut continuable = Vec::new();
    let mut signal_continuable = Vec::new();
    let mut scanned = 0usize;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if path.is_dir() {
                if name == "target" || name == "tests" {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !name.ends_with(".rs") || name.ends_with("_test.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            scanned += 1;
            let rel = path.to_string_lossy().replace('\\', "/");
            if text.contains("ContinuableQuit::") && !rel.ends_with("eval/command_loop.rs") {
                continuable.push(rel.clone());
            }
            if text.contains("fn signal_continuable") {
                signal_continuable.push(rel);
            }
        }
    }
    assert!(scanned > 100, "scan saw only {scanned} files");
    assert!(
        continuable.is_empty(),
        "only command_loop may consume ContinuableQuit: {continuable:?}"
    );
    assert!(
        signal_continuable.is_empty(),
        "signal_continuable must stay deleted: {signal_continuable:?}"
    );
    let command_loop = source("src/emacs_core/runtime/eval/command_loop.rs");
    assert!(command_loop.contains("ContinuableQuit::quit().into_flow()"));
}
