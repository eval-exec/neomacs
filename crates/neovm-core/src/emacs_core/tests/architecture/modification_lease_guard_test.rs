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
    fn visit_item_fn(&mut self, func: &'ast syn::ItemFn) {
        if cfg_is_non_shipping(&func.attrs) {
            return;
        }
        visit::visit_item_fn(self, func);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if cfg_is_non_shipping(&item.attrs) {
            return;
        }
        visit::visit_item_impl(self, item);
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if cfg_is_non_shipping(&module.attrs) {
            return;
        }
        visit::visit_item_mod(self, module);
    }

    fn visit_impl_item_fn(&mut self, method: &'ast syn::ImplItemFn) {
        if cfg_is_non_shipping(&method.attrs) {
            return;
        }
        visit::visit_impl_item_fn(self, method);
    }

    fn visit_item_macro(&mut self, mac: &'ast syn::ItemMacro) {
        if cfg_is_non_shipping(&mac.attrs) {
            return;
        }
        // `Visit` does not walk `macro_rules!` token streams. A mint hidden
        // in a macro body would otherwise compile and pass this guard.
        let text = mac.mac.tokens.to_string();
        for name in self.banned {
            if text
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| word == *name)
            {
                self.hits.push((*name).to_string());
            }
        }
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

/// `cfg(test)` and `cfg(any(test, feature = "test-support"))` items are
/// absent from a shipping build. `cfg(not(test))` is the shipping arm.
fn cfg_is_non_shipping(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let Ok(list) = attr.meta.require_list() else {
            return false;
        };
        let text = list.tokens.to_string().replace(' ', "");
        if text.contains("not(test") || text.contains("not(any(test") {
            return false;
        }
        text == "test" || text.contains("\"test-support\"")
    })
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

/// Buffer mutators whose names are unique. `insert` is not here: `Vec` and
/// `String` use that identifier. A call whose receiver is `get_mut` or
/// `current_buffer_mut` is still rejected below.
const BUFFER_MUTATORS: &[&str] = &[
    "delete_emacs_byte_range",
    "replace_emacs_byte_range_lisp_string",
    "replace_lisp_string_with_text_props",
];

#[test]
fn macro_body_mint_is_visible_to_the_walker() {
    let source = r#"
        macro_rules! sneak {
            ($id:expr) => {
                ModificationPermit::from_hook_decision($id);
                buffer.delete_emacs_byte_range($id);
            };
        }
    "#;
    let hits = banned_mentions(
        &parse(source),
        &["from_hook_decision", "delete_emacs_byte_range"],
    );
    assert!(
        hits.iter().any(|name| name == "from_hook_decision"),
        "a macro_rules body mint is visible, got {hits:?}"
    );
    assert!(
        hits.iter().any(|name| name == "delete_emacs_byte_range"),
        "a macro_rules body mutator is visible, got {hits:?}"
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
fn minted_stays_inside_the_buffer_module() {
    let mut violations = Vec::new();
    for (rel, source) in
        production_sources_mentioning(&["ModificationPermit::minted", "from_hook_decision"])
    {
        if rel.ends_with("modification_lease_guard_test.rs") {
            continue;
        }
        if rel.contains("neovm-edit/src/buffer/") {
            if source.contains("from_hook_decision") {
                violations.push(format!("{rel} still names from_hook_decision"));
            }
            continue;
        }
        violations.push(rel);
    }
    assert!(
        violations.is_empty(),
        "permit mint escaped the buffer module: {violations:?}"
    );
}

#[test]
fn buffer_mutators_stay_inside_the_buffer_module() {
    let mut violations = Vec::new();
    for (rel, source) in production_sources_mentioning(BUFFER_MUTATORS) {
        // Benches compile with the test-support feature, where these methods
        // are public. A shipping lib build does not.
        if rel.contains("neovm-edit/src/buffer/") || rel.contains("/benches/") {
            continue;
        }
        let file = syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {rel}: {error}"));
        for hit in banned_mentions(&file, BUFFER_MUTATORS) {
            violations.push(format!("{rel} calls {hit}"));
        }
        for hit in get_mut_insert_calls(&file) {
            violations.push(format!("{rel} calls {hit}"));
        }
    }
    assert!(
        violations.is_empty(),
        "buffer mutator outside crate::buffer: {violations:?}"
    );
}

fn get_mut_insert_calls(file: &syn::File) -> Vec<String> {
    let mut scan = GetMutInsert { hits: Vec::new() };
    scan.visit_file(file);
    scan.hits
}

struct GetMutInsert {
    hits: Vec<String>,
}

impl<'ast> Visit<'ast> for GetMutInsert {
    fn visit_item_fn(&mut self, func: &'ast syn::ItemFn) {
        if cfg_is_non_shipping(&func.attrs) {
            return;
        }
        visit::visit_item_fn(self, func);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "insert" && receiver_is_buffer_mutator(&call.receiver) {
            self.hits
                .push("insert on get_mut/current_buffer_mut".to_string());
        }
        visit::visit_expr_method_call(self, call);
    }
}

fn receiver_is_buffer_mutator(expr: &syn::Expr) -> bool {
    let syn::Expr::MethodCall(inner) = expr else {
        return false;
    };
    inner.method == "get_mut" || inner.method == "current_buffer_mut"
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
