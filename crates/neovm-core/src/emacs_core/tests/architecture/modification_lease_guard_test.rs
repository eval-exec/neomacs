//! The coding insert goes through `ModificationLease`, and the lease owns the
//! change markers handed to overlay modification-hooks.
//!
//! The check parses Rust. Comments are not syntax, and a function name matches
//! the identifier exactly, so a decoy prefix cannot stand in for the real item.

use std::path::PathBuf;

use syn::visit::{self, Visit};

const RAW_INSERTS: &[&str] = &[
    "insert_lisp_string_into_buffer",
    "insert_lisp_string_into_buffer_before_markers",
    "insert_lisp_string_with_change_hooks_in_buffer",
];

const STORAGE_DOORS: &[&str] = &[
    "insert_storage",
    "insert_storage_in_view",
    "insert_storage_before_markers",
];

const INSERTERS: &[&str] = &[
    "insert_lisp_string_into_buffer",
    "insert_lisp_string_into_buffer_before_markers",
];

const CALLERS: &[&str] = &[
    "neovm-text/src/encoding/mule_destination.rs",
    "neovm-text/src/emacs_core/text/json/mod.rs",
    "neovm-system/src/emacs_core/system/process/builtins.rs",
    "neovm-system/src/emacs_core/system/fileio/mod.rs",
    "neovm-core/src/emacs_core/commands/minibuffer/mod.rs",
    "neovm-eval/src/emacs_core/lisp/native/builtins/misc_pure.rs",
    "neovm-eval/src/emacs_core/lisp/native/builtins/treesit.rs",
    "neovm-eval/src/emacs_core/lisp/native/builtins/misc_eval.rs",
];

#[test]
fn coding_insert_uses_the_modification_lease() {
    let file = parse_repo("neovm-text/src/encoding.rs");
    let violations = coding_violations(&file);
    assert!(
        violations.is_empty(),
        "encoding.rs must insert through the lease, got {violations:?}"
    );
}

#[test]
fn before_change_hands_fetched_bounds_to_overlay_hooks() {
    let file = parse_repo("neovm-edit/src/emacs_core/editing/editfns/mod.rs");
    assert!(
        overlay_call_error(&file).is_none(),
        "overlay hooks must receive fetch_start and fetch_end: {:?}",
        overlay_call_error(&file)
    );
    assert!(
        lease_marker_error(&file).is_none(),
        "the lease must own the preserved markers: {:?}",
        lease_marker_error(&file)
    );
}

#[test]
fn raw_inserters_stay_crate_private() {
    for relative in [
        "neovm-edit/src/buffer/insdel.rs",
        "neovm-edit/src/buffer/manager_view.rs",
    ] {
        let file = parse_repo(relative);
        let violations = inserter_visibility_violations(&file);
        assert!(
            violations.is_empty(),
            "{relative} rejects a public raw inserter, got {violations:?}"
        );
    }
}

#[test]
fn production_callers_use_the_lease_door() {
    for relative in CALLERS {
        let file = parse_repo(relative);
        let violations = banned_mentions(&file, RAW_INSERTS);
        assert!(
            violations.is_empty(),
            "{relative} rejects a raw buffer insert, got {violations:?}"
        );
    }
}

#[test]
fn b1_helper_raw_insert_rejects() {
    // The lease name survives only as a comment. A helper holds the raw insert.
    let source = r#"
        fn insert_coding_result() {
            // ModificationLease::insert_coding_gap
            raw_put();
        }
        fn raw_put() {
            ctx.buffers_view_mut().insert_lisp_string_into_buffer(id, text);
        }
    "#;
    let violations = coding_violations(&parse(source));
    assert!(
        !violations.is_empty(),
        "b1 helper raw insert rejects the lease"
    );
}

#[test]
fn b2_region_branch_raw_insert_rejects() {
    let source = r#"
        fn insert_coding_result() {
            ModificationLease::insert_coding_gap(ctx, buffer_id, text);
        }
        fn builtin_coding_region() {
            ctx.buffers_view_mut().insert_lisp_string_into_buffer(buffer_id, text);
        }
    "#;
    let violations = coding_violations(&parse(source));
    assert!(
        !violations.is_empty(),
        "b2 other-buffer raw insert rejects the lease"
    );
}

#[test]
fn b3_decoy_function_prefix_rejects() {
    let source = r#"
        fn insert_coding_result_decoy() {
            let _ = "ModificationLease::insert_coding_gap";
        }
        fn insert_coding_result() {
            ctx.buffers_view_mut().insert_lisp_string_into_buffer(buffer_id, text);
        }
    "#;
    let violations = coding_violations(&parse(source));
    assert!(
        !violations.is_empty(),
        "b3 decoy prefix rejects the lease; the real function raw-inserts"
    );
}

#[test]
fn b4_comment_only_fetch_names_rejects() {
    let source = r#"
        fn run_before_change_hooks() {
            run_recorded_overlay_change_hooks(
                host,
                Value::NIL,
                /* fetch_start */ Value::fixnum(lisp_beg),
                /* fetch_end */ Value::fixnum(lisp_end),
                None,
            );
        }
        struct ModificationLease {
            start_marker: Option<Value>,
            end_marker: Option<Value>,
        }
    "#;
    let error = overlay_call_error(&parse(source));
    assert!(
        error.is_some(),
        "b4 comment-only fetch names rejects the overlay call"
    );
}

#[test]
fn public_raw_inserter_rejects() {
    let source = r#"
        impl BufferManager {
            pub fn insert_lisp_string_into_buffer(&mut self) {}
            pub fn insert_lisp_string_into_buffer_before_markers(&mut self) {}
        }
    "#;
    let violations = inserter_visibility_violations(&parse(source));
    assert!(
        violations.len() == 2,
        "a public raw inserter rejects the crate-private door, got {violations:?}"
    );
}

fn coding_violations(file: &syn::File) -> Vec<String> {
    let mut violations = banned_mentions(file, &joined_ban());
    let mut found = false;
    for_each_fn(file, &mut |func| {
        if func.sig.ident != "insert_coding_result" {
            return;
        }
        found = true;
        if !block_mentions(&func.block, "insert_coding_gap") {
            violations.push("insert_coding_result does not call insert_coding_gap".to_string());
        }
    });
    if !found {
        violations.push("missing fn insert_coding_result".to_string());
    }
    violations
}

fn joined_ban() -> Vec<&'static str> {
    RAW_INSERTS.iter().chain(STORAGE_DOORS).copied().collect()
}

fn overlay_call_error(file: &syn::File) -> Option<String> {
    let mut found = false;
    let mut error = None;
    for_each_fn(file, &mut |func| {
        if func.sig.ident != "run_before_change_hooks" {
            return;
        }
        found = true;
        let mut calls = OverlayCalls::default();
        calls.visit_block(&func.block);
        if calls.calls == 0 {
            error = Some("run_before_change_hooks never calls the overlay hooks".to_string());
        } else if !calls.errors.is_empty() {
            error = Some(calls.errors.join("; "));
        }
    });
    if !found {
        return Some("missing fn run_before_change_hooks".to_string());
    }
    error
}

fn lease_marker_error(file: &syn::File) -> Option<String> {
    let mut found = false;
    let mut ok = false;
    for item in &file.items {
        let syn::Item::Struct(item) = item else {
            continue;
        };
        if item.ident != "ModificationLease" {
            continue;
        }
        found = true;
        let syn::Fields::Named(fields) = &item.fields else {
            continue;
        };
        let names: Vec<_> = fields
            .named
            .iter()
            .filter_map(|field| field.ident.as_ref().map(ToString::to_string))
            .collect();
        ok = names.iter().any(|name| name == "start_marker")
            && names.iter().any(|name| name == "end_marker");
    }
    if !found {
        return Some("missing struct ModificationLease".to_string());
    }
    if !ok {
        return Some("ModificationLease is missing start_marker and end_marker".to_string());
    }
    None
}

fn inserter_visibility_violations(file: &syn::File) -> Vec<String> {
    let mut found = Vec::new();
    let mut violations = Vec::new();
    for_each_method(file, &mut |method| {
        if !INSERTERS.iter().any(|name| method.sig.ident == name) {
            return;
        }
        found.push(method.sig.ident.to_string());
        if !is_pub_crate(&method.vis) {
            violations.push(format!(
                "{} is {}, not pub(crate)",
                method.sig.ident,
                visibility_label(&method.vis)
            ));
        }
    });
    for name in INSERTERS {
        if !found.iter().any(|found| found == name) {
            violations.push(format!("missing {name}"));
        }
    }
    violations
}

fn banned_mentions(file: &syn::File, banned: &[&str]) -> Vec<String> {
    let mut scan = MentionScan {
        banned,
        hits: Vec::new(),
    };
    scan.visit_file(file);
    scan.hits
}

fn block_mentions(block: &syn::Block, name: &str) -> bool {
    let mut scan = MentionScan {
        banned: &[name],
        hits: Vec::new(),
    };
    scan.visit_block(block);
    !scan.hits.is_empty()
}

struct MentionScan<'a> {
    banned: &'a [&'a str],
    hits: Vec<String>,
}

impl<'ast> Visit<'ast> for MentionScan<'_> {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.note(&call.method);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if let Some(segment) = path.path.segments.last() {
            self.note(&segment.ident);
        }
        visit::visit_expr_path(self, path);
    }
}

impl MentionScan<'_> {
    fn note(&mut self, ident: &syn::Ident) {
        if self.banned.iter().any(|name| ident == name) {
            self.hits.push(ident.to_string());
        }
    }
}

#[derive(Default)]
struct OverlayCalls {
    calls: usize,
    errors: Vec<String>,
}

impl<'ast> Visit<'ast> for OverlayCalls {
    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if path_last(&call.func).as_deref() == Some("run_recorded_overlay_change_hooks") {
            self.calls += 1;
            let start_ok = call
                .args
                .get(2)
                .is_some_and(|arg| is_method(arg, "fetch_start"));
            let end_ok = call
                .args
                .get(3)
                .is_some_and(|arg| is_method(arg, "fetch_end"));
            if !start_ok || !end_ok {
                self.errors
                    .push("overlay hook arguments are not fetch_start and fetch_end".to_string());
            }
        }
        visit::visit_expr_call(self, call);
    }
}

fn path_last(expr: &syn::Expr) -> Option<String> {
    let syn::Expr::Path(path) = expr else {
        return None;
    };
    path.path
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
}

fn is_method(expr: &syn::Expr, name: &str) -> bool {
    matches!(expr, syn::Expr::MethodCall(call) if call.method == name)
}

fn is_pub_crate(vis: &syn::Visibility) -> bool {
    let syn::Visibility::Restricted(restricted) = vis else {
        return false;
    };
    restricted.path.segments.len() == 1 && restricted.path.segments[0].ident == "crate"
}

fn visibility_label(vis: &syn::Visibility) -> &'static str {
    match vis {
        syn::Visibility::Public(_) => "pub",
        syn::Visibility::Restricted(_) => "restricted",
        syn::Visibility::Inherited => "private",
    }
}

fn for_each_fn<'a>(file: &'a syn::File, visit: &mut dyn FnMut(&'a syn::ItemFn)) {
    walk_items(&file.items, visit);
}

fn walk_items<'a>(items: &'a [syn::Item], visit: &mut dyn FnMut(&'a syn::ItemFn)) {
    for item in items {
        match item {
            syn::Item::Fn(func) => visit(func),
            syn::Item::Mod(module) => {
                if let Some((_, nested)) = &module.content {
                    walk_items(nested, visit);
                }
            }
            _ => {}
        }
    }
}

fn for_each_method<'a>(file: &'a syn::File, visit: &mut dyn FnMut(&'a syn::ImplItemFn)) {
    walk_methods(&file.items, visit);
}

fn walk_methods<'a>(items: &'a [syn::Item], visit: &mut dyn FnMut(&'a syn::ImplItemFn)) {
    for item in items {
        match item {
            syn::Item::Impl(item) => {
                for member in &item.items {
                    if let syn::ImplItem::Fn(method) = member {
                        visit(method);
                    }
                }
            }
            syn::Item::Mod(module) => {
                if let Some((_, nested)) = &module.content {
                    walk_methods(nested, visit);
                }
            }
            _ => {}
        }
    }
}

/// Storage mutators that edit by `BufferId` and run no before-change.
/// They stay inside `crate::buffer`. A mention outside that module is a
/// second door.
const RAW_STORAGE: &[&str] = &[
    "insert_into_buffer_raw",
    "insert_lisp_string_into_buffer_raw",
    "insert_into_buffer_before_markers_raw",
    "insert_lisp_string_into_buffer_before_markers_raw",
    "delete_buffer_emacs_byte_range_raw",
    "delete_buffer_measured_region_raw",
    "replace_buffer_emacs_byte_range_lisp_string_raw",
    "replace_buffer_measured_region_lisp_string_raw",
    "replace_buffer_contents_raw",
    "replace_buffer_contents_lisp_string_raw",
];

/// `(path suffix, function)` pairs allowed to call `from_hook_decision`.
/// The function already ran before-change, or it is the site that decided
/// not to. `begin` and `replace_contents` are keyed by file: those names
/// occur all over the tree.
const HOOK_DECISION_ALLOW: &[(&str, &str)] = &[
    (
        "system/fileio/mod.rs",
        "signal_and_delete_file_replace_region",
    ),
    (
        "system/fileio/mod.rs",
        "signal_and_insert_file_replace_text",
    ),
    (
        "system/fileio/mod.rs",
        "insert_file_contents_into_current_buffer_in_state",
    ),
    ("system/fileio/mod.rs", "insert_prepared_file_contents"),
    ("system/fileio/mod.rs", "decide_auto_coding_from_probe"),
    (
        "system/fileio/mod.rs",
        "delete_staged_bytes_for_auto_coding_probe_unwind",
    ),
    ("system/callproc/mod.rs", "builtin_call_process_region_impl"),
    (
        "system/process/builtins.rs",
        "insert_default_process_buffer_payload",
    ),
    (
        "commands/minibuffer/mod.rs",
        "install_minibuffer_buffer_contents",
    ),
    (
        "commands/minibuffer/window_state.rs",
        "erase_expired_minibuffer_buffer_in_state",
    ),
    (
        "commands/minibuffer/window_state.rs",
        "find_or_create_minibuffer_buffer_in_state",
    ),
    ("editing/editfns/mod.rs", "builtin_erase_buffer"),
    ("builtins/misc_pure.rs", "message_dolog"),
    ("builtins/misc_eval.rs", "write_terpri_output"),
    ("builtins/misc_eval.rs", "finish_write_char_in_eval"),
    ("builtins/treesit.rs", "builtin_treesit_parse_string"),
    (
        "runtime/eval/context_api.rs",
        "mirror_message_to_echo_area_buffer",
    ),
    ("code_conversion_workspace.rs", "replace_contents"),
    ("code_conversion_workspace.rs", "prepare_work_buffer"),
    ("encoding/mule_destination.rs", "begin"),
    (
        "builtins/search.rs",
        "builtin_replace_match_with_state_and_flags",
    ),
];

#[test]
fn unlisted_from_hook_decision_rejects() {
    let source = r#"
        impl Sink {
            fn begin(&mut self) {
                ModificationPermit::from_hook_decision(id);
            }
        }
        fn sneak() {
            ModificationPermit::from_hook_decision(id);
        }
    "#;
    let hits = function_mentions(&parse(source), &["from_hook_decision"]);
    assert!(
        hits.iter()
            .any(|(func, name)| func == "sneak" && name == "from_hook_decision"),
        "an unlisted continuation mint rejects from_hook_decision, got {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|(func, name)| func == "begin" && name == "from_hook_decision"),
        "an impl method mint rejects from_hook_decision when the walker skips it, got {hits:?}"
    );
}

#[test]
fn raw_storage_outside_buffer_rejects() {
    let source = r#"
        fn sneak() {
            buffers.insert_into_buffer_raw(id, text);
        }
    "#;
    let hits = banned_mentions(&parse(source), RAW_STORAGE);
    assert!(
        !hits.is_empty(),
        "a raw storage door outside the buffer module rejects the call"
    );
}

#[test]
fn from_hook_decision_stays_on_the_continuation_allowlist() {
    let mut violations = Vec::new();
    for (rel, source) in production_sources_mentioning(&["from_hook_decision"]) {
        let file = syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {rel}: {error}"));
        for (func, name) in function_mentions(&file, &["from_hook_decision"]) {
            if !hook_decision_allowed(&rel, &func) {
                violations.push(format!("{rel}::{func} mints {name}"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "from_hook_decision outside the continuation allowlist: {violations:?}"
    );
}

#[test]
fn raw_storage_stays_inside_the_buffer_module() {
    let mut violations = Vec::new();
    for (rel, source) in production_sources_mentioning(RAW_STORAGE) {
        if rel.contains("neovm-edit/src/buffer/") {
            continue;
        }
        let file = syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {rel}: {error}"));
        for hit in banned_mentions(&file, RAW_STORAGE) {
            violations.push(format!("{rel} calls {hit}"));
        }
    }
    assert!(
        violations.is_empty(),
        "raw storage door outside crate::buffer: {violations:?}"
    );
}

fn hook_decision_allowed(rel: &str, func: &str) -> bool {
    HOOK_DECISION_ALLOW
        .iter()
        .any(|(suffix, name)| rel.ends_with(suffix) && func == *name)
}

fn function_mentions(file: &syn::File, watched: &[&str]) -> Vec<(String, String)> {
    let mut scan = FunctionMention {
        watched,
        stack: Vec::new(),
        hits: Vec::new(),
    };
    scan.visit_file(file);
    scan.hits
}

struct FunctionMention<'a> {
    watched: &'a [&'a str],
    stack: Vec<String>,
    hits: Vec<(String, String)>,
}

impl<'ast> Visit<'ast> for FunctionMention<'_> {
    fn visit_item_fn(&mut self, func: &'ast syn::ItemFn) {
        self.stack.push(func.sig.ident.to_string());
        visit::visit_item_fn(self, func);
        self.stack.pop();
    }

    fn visit_impl_item_fn(&mut self, method: &'ast syn::ImplItemFn) {
        self.stack.push(method.sig.ident.to_string());
        visit::visit_impl_item_fn(self, method);
        self.stack.pop();
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.note(&call.method);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if let Some(segment) = path.path.segments.last() {
            self.note(&segment.ident);
        }
        visit::visit_expr_path(self, path);
    }
}

impl FunctionMention<'_> {
    fn note(&mut self, ident: &syn::Ident) {
        if self.watched.iter().any(|name| ident == name) {
            let func = self
                .stack
                .last()
                .cloned()
                .unwrap_or_else(|| "<module>".to_string());
            self.hits.push((func, ident.to_string()));
        }
    }
}

/// Rust sources under `crates/`, excluding `tests/` and `target/`.
/// A file is returned only when its text contains one of `needles`.
fn production_sources_mentioning(needles: &[&str]) -> Vec<(String, String)> {
    // `CARGO_MANIFEST_DIR` is already `crates/neovm-core`. `..` is the
    // crates tree. A further `crates` segment does not exist.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut stack = vec![root.clone()];
    let mut out = Vec::new();
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()));
        for entry in entries {
            let entry = entry.unwrap_or_else(|error| panic!("read {}: {error}", dir.display()));
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if path.is_dir() {
                if name == "tests" || name == "target" || name.starts_with('.') {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !name.ends_with(".rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            if !needles.iter().any(|needle| source.contains(needle)) {
                continue;
            }
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, source));
        }
    }
    out
}

fn parse(source: &str) -> syn::File {
    syn::parse_file(source).unwrap_or_else(|error| panic!("parse fixture: {error}"))
}

fn parse_repo(relative: &str) -> syn::File {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(relative);
    let source = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}
