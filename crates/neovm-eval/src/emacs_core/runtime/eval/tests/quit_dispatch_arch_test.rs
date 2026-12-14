//! Quit-dispatch Lisp runs only on [`GcInhibitGuard`].
//!
//! A `fn dispatch_quit` whose receiver is not the guard fails. `ContinuableQuit::quit`
//! is called only from that method.

use std::fs;
use std::path::Path;

fn fn_span<'a>(src: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("fn {name}");
    let start = src.find(&needle)?;
    let rest = &src[start..];
    let brace = rest.find('{')?;
    let mut depth = 0i32;
    for (i, c) in rest[brace..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&rest[..=brace + i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn impl_name_before(src: &str, fn_at: usize) -> Option<String> {
    let before = &src[..fn_at];
    let impl_at = before.rfind("\nimpl ")?;
    let after = before[impl_at + "\nimpl ".len()..].trim_start();
    let name: String = after
        .chars()
        .take_while(|c| *c != '{' && *c != '\n')
        .collect();
    Some(name)
}

/// `Err` when `fn dispatch_quit` is not a method of `GcInhibitGuard`.
fn check_dispatch_quit_receiver(src: &str) -> Result<(), String> {
    let mut search = src;
    let mut offset = 0usize;
    let mut found = 0u32;
    while let Some(rel) = search.find("fn dispatch_quit") {
        let at = offset + rel;
        let name = impl_name_before(src, at)
            .ok_or_else(|| format!("fn dispatch_quit at {at} has no enclosing impl"))?;
        if !name.contains("GcInhibitGuard") {
            return Err(format!(
                "fn dispatch_quit is on `{name}`, not GcInhibitGuard"
            ));
        }
        found += 1;
        let next = at + "fn dispatch_quit".len();
        offset = next;
        search = &src[next..];
    }
    if found == 0 {
        return Err("no fn dispatch_quit".to_owned());
    }
    Ok(())
}

fn skip_source(path: &Path) -> bool {
    let text = path.to_string_lossy();
    if text.contains("/target/") || text.contains("/tests/") {
        return true;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with("_test.rs"))
}

fn walk_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("target") {
                continue;
            }
            walk_rs(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") && !skip_source(&path) {
            out.push(path);
        }
    }
}

#[test]
fn dispatch_quit_outside_the_guard_fails_the_arch_check() {
    let fixture = "\nimpl Context {\n    fn dispatch_quit(&mut self) {}\n}\n";
    let err = check_dispatch_quit_receiver(fixture).expect_err("ungarded dispatch must fail");
    assert!(
        err.contains("Context"),
        "the failure must name the wrong receiver, got {err}"
    );
}

#[test]
fn quit_dispatch_is_only_reachable_through_the_guard() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    walk_rs(&root.join("crates"), &mut files);
    assert!(
        files.len() > 100,
        "arch scan saw {} files; a short walk is not the tree",
        files.len()
    );

    let command_loop = fs::read_to_string(
        root.join("crates/neovm-eval/src/emacs_core/runtime/eval/command_loop.rs"),
    )
    .expect("command_loop.rs");
    check_dispatch_quit_receiver(&command_loop).expect("dispatch_quit stays on the guard");

    for (fn_name, must_contain) in [
        ("process_quit_flag", "enter_quit_dispatch"),
        ("maybe_quit_slow", "enter_quit_dispatch"),
        ("maybe_quit_before_gc_slow", "enter_quit_dispatch"),
        ("maybe_quit(", "maybe_quit_hot_ok"),
    ] {
        let body = fn_span(&command_loop, fn_name).unwrap_or_else(|| panic!("missing {fn_name}"));
        assert!(
            body.contains(must_contain),
            "{fn_name} must contain {must_contain}"
        );
    }
    let hot = fn_span(&command_loop, "maybe_quit(").expect("maybe_quit");
    assert!(
        !hot.contains("enter_quit_dispatch"),
        "the hot poll must not take the inhibit"
    );

    let poll =
        fs::read_to_string(root.join("crates/neovm-eval/src/emacs_core/runtime/eval/poll_due.rs"))
            .expect("poll_due.rs");
    let poll_fn = fn_span(&poll, "poll_quit_dispatching").expect("poll_quit_dispatching");
    assert!(
        poll_fn.contains("maybe_quit("),
        "poll_quit_dispatching must keep calling maybe_quit"
    );

    let mut quit_calls = Vec::new();
    for path in &files {
        let text = fs::read_to_string(path).unwrap_or_default();
        if text.contains("ContinuableQuit::quit") {
            quit_calls.push(path.clone());
        }
    }
    assert_eq!(
        quit_calls.len(),
        1,
        "ContinuableQuit::quit must have one production caller, found {quit_calls:?}"
    );
    let caller = fs::read_to_string(&quit_calls[0]).expect("caller");
    let dispatch = fn_span(&caller, "dispatch_quit").expect("dispatch_quit body");
    assert!(
        dispatch.contains("ContinuableQuit::quit"),
        "the only ContinuableQuit::quit call must sit in dispatch_quit"
    );
}
