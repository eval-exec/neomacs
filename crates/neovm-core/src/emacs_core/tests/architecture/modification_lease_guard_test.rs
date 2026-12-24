//! The coding insert goes through `ModificationLease`, and the lease owns the
//! change markers handed to overlay modification-hooks.
//!
//! The check parses Rust. Comments are not syntax, and a function name matches
//! the identifier exactly, so a decoy prefix cannot stand in for the real item.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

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
    for (relative, required) in [
        ("neovm-edit/src/buffer/insdel.rs", INSERTERS),
        (
            "neovm-edit/src/buffer/manager_view.rs",
            &["insert_lisp_string_into_buffer"][..],
        ),
    ] {
        let file = parse_repo(relative);
        let violations = inserter_visibility_violations(&file, required);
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
    let violations = inserter_visibility_violations(&parse(source), INSERTERS);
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

fn inserter_visibility_violations(file: &syn::File, required: &[&str]) -> Vec<String> {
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
    for name in required {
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
/// absent from a shipping build. `cfg(not(test))` and
/// `cfg(not(feature = "test-support"))` are shipping arms: a predicate is
/// non-shipping only when it is false with `test` unset and the
/// `test-support` feature off. Mentioning the feature name inside `not(...)`
/// does not hide the item.
fn is_rust_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| attr.path().is_ident("test"))
}

fn cfg_is_non_shipping(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let Ok(list) = attr.meta.require_list() else {
            return false;
        };
        match cfg_holds_when_shipping(&list.tokens.to_string()) {
            Some(holds) => !holds,
            // An unrecognized predicate is scanned. Skipping it would hide a
            // shipping mutator.
            None => false,
        }
    })
}

/// Shipping build: `cfg(test)` is false and `feature = "test-support"` is off.
/// Other idents (`unix`, `debug_assertions`) are treated as present so the
/// guard still walks that code.
fn cfg_holds_when_shipping(input: &str) -> Option<bool> {
    let mut parser = CfgParser { s: input, i: 0 };
    let value = parser.parse_expr()?;
    parser.skip_ws();
    if parser.i != parser.s.len() {
        return None;
    }
    Some(value)
}

struct CfgParser<'a> {
    s: &'a str,
    i: usize,
}

impl CfgParser<'_> {
    fn skip_ws(&mut self) {
        while self.s[self.i..].starts_with(|c: char| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.s[self.i..].chars().next()
    }

    fn consume_byte(&mut self, byte: char) -> Option<()> {
        self.skip_ws();
        if self.peek() == Some(byte) {
            self.i += byte.len_utf8();
            Some(())
        } else {
            None
        }
    }

    fn consume_ident(&mut self, word: &str) -> bool {
        self.skip_ws();
        let rest = &self.s[self.i..];
        if !rest.starts_with(word) {
            return false;
        }
        let after = rest[word.len()..].chars().next();
        if after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
        self.i += word.len();
        true
    }

    fn parse_ident(&mut self) -> Option<String> {
        self.skip_ws();
        let start = self.i;
        for c in self.s[self.i..].chars() {
            if c.is_ascii_alphanumeric() || c == '_' {
                self.i += c.len_utf8();
            } else {
                break;
            }
        }
        if self.i == start {
            None
        } else {
            Some(self.s[start..self.i].to_string())
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.consume_byte('"')?;
        let start = self.i;
        while let Some(c) = self.peek() {
            self.i += c.len_utf8();
            if c == '"' {
                return Some(self.s[start..self.i - 1].to_string());
            }
        }
        None
    }

    fn parse_expr(&mut self) -> Option<bool> {
        self.skip_ws();
        if self.consume_ident("not") {
            self.consume_byte('(')?;
            let inner = self.parse_expr()?;
            self.consume_byte(')')?;
            return Some(!inner);
        }
        if self.consume_ident("any") {
            return self.parse_folded(|a, b| a || b, false);
        }
        if self.consume_ident("all") {
            return self.parse_folded(|a, b| a && b, true);
        }
        if self.consume_ident("feature") {
            self.consume_byte('=')?;
            let name = self.parse_string()?;
            return Some(name != "test-support");
        }
        if self.consume_ident("test") {
            return Some(false);
        }
        self.parse_ident()?;
        Some(true)
    }

    fn parse_folded(&mut self, fold: fn(bool, bool) -> bool, empty: bool) -> Option<bool> {
        self.consume_byte('(')?;
        let mut acc = empty;
        let mut seen = false;
        loop {
            self.skip_ws();
            if self.peek() == Some(')') {
                self.i += 1;
                return Some(acc);
            }
            if seen {
                self.consume_byte(',')?;
            }
            let item = self.parse_expr()?;
            acc = if seen { fold(acc, item) } else { item };
            seen = true;
        }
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
fn minted_stays_a_private_function_of_permit_rs() {
    let mut violations = Vec::new();
    let mut found_private_minted = false;
    for (rel, source) in production_sources_mentioning(&[
        "fn minted",
        "ModificationPermit::minted",
        "from_hook_decision",
    ]) {
        if rel.ends_with("modification_lease_guard_test.rs") {
            continue;
        }
        let file = syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {rel}: {error}"));
        if rel.ends_with("neovm-edit/src/buffer/permit.rs") {
            let minted = private_minted_fns(&file);
            found_private_minted = minted == 1;
            if minted != 1 {
                violations.push(format!("{rel} has {minted} private fn minted, want 1"));
            }
            if mentions_ident(&file, "from_hook_decision") {
                violations.push(format!("{rel} still names from_hook_decision"));
            }
            continue;
        }
        violations.push(rel);
    }
    assert!(
        found_private_minted,
        "permit.rs must keep one private fn minted"
    );
    assert!(
        violations.is_empty(),
        "the permit mint is not private to permit.rs: {violations:?}"
    );
}

#[test]
fn skip_reasons_are_a_closed_enum() {
    let permit = parse_repo("neovm-edit/src/buffer/permit.rs");
    let variants = skip_before_change_variants(&permit);
    let mut expect = SKIP_VARIANTS.to_vec();
    expect.sort();
    assert_eq!(variants, expect, "SkipBeforeChange variants drifted");

    let mut found = Vec::new();
    for_each_method(&permit, &mut |method| {
        let name = method.sig.ident.to_string();
        if !name.starts_with("for_") {
            return;
        }
        found.push(name);
        assert!(
            is_pub_in_buffer(&method.vis),
            "{} is {}, not pub(in crate::buffer)",
            method.sig.ident,
            visibility_label(&method.vis)
        );
        assert!(
            method
                .sig
                .inputs
                .iter()
                .any(|arg| input_type_mentions(arg, "SkipBeforeChange")),
            "{} does not take SkipBeforeChange",
            method.sig.ident
        );
    });
    assert_eq!(found, vec!["for_skip".to_string()]);

    let owners = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("neovm-edit/src/buffer/skip_owners.rs"),
    )
    .expect("skip_owners.rs");
    assert!(
        !owners.contains("Proof"),
        "skip owners still carry a Proof type"
    );
    assert!(
        !owners.contains("for_code_conversion_work") && !owners.contains("from_hook_decision"),
        "skip owners still name a per-reason mint"
    );
    for variant in SKIP_VARIANTS {
        let needle = format!("SkipBeforeChange::{variant}");
        assert!(
            owners.contains(&needle),
            "skip owners never construct {needle}"
        );
    }
}

#[test]
fn skip_owner_calls_stay_on_the_allowlist() {
    let mut violations = Vec::new();
    for (rel, source) in production_sources_mentioning(SKIP_DOORS) {
        if SKIP_DOOR_CALLERS
            .iter()
            .any(|allowed| rel.ends_with(allowed))
        {
            continue;
        }
        let file = syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {rel}: {error}"));
        for hit in banned_mentions(&file, SKIP_DOORS) {
            violations.push(format!("{rel} calls {hit}"));
        }
    }
    assert!(
        violations.is_empty(),
        "skip-owner call outside the allowlist: {violations:?}"
    );
}

#[test]
fn casify_and_transpose_take_a_permit() {
    for relative in [
        "neovm-edit/src/buffer/insdel.rs",
        "neovm-edit/src/buffer/manager_view.rs",
    ] {
        let file = parse_repo(relative);
        for name in [
            "casify_replace_buffer_region_with_expansions",
            "transpose_buffer_regions",
        ] {
            let mut found = 0;
            for_each_method(&file, &mut |method| {
                if method.sig.ident != name {
                    return;
                }
                found += 1;
                assert!(
                    method.sig.inputs.iter().any(input_mentions_permit),
                    "{relative} {name} has no ModificationPermit parameter"
                );
            });
            assert_eq!(found, 1, "{relative} is missing {name}");
        }
    }
}

#[test]
fn carried_lisp_values_have_no_raw_value_field() {
    let checks = [
        (
            "neovm-edit/src/emacs_core/editing/editfns/mod.rs",
            &["HookCarried", "ConversionRoot", "CodingObjectEdit"][..],
        ),
        (
            "neovm-text/src/encoding/mule_destination.rs",
            &["Written"][..],
        ),
    ];
    for (relative, names) in checks {
        let file = parse_repo(relative);
        let violations = raw_value_fields(&file, names);
        assert!(
            violations.is_empty(),
            "{relative} holds a raw Value across a hook: {violations:?}"
        );
    }
}

#[test]
fn carried_reads_are_pinned_before_the_hook() {
    let bare = parse(
        r#"
        impl Lease {
            fn insert_coding_gap(&mut self) {
                let saved = host.visible_variable_value_or_nil(mark);
                let _ = HookCarried::pin(host.push_specpdl_root_slot(saved));
            }
        }
        "#,
    );
    assert!(
        !carried_read_errors(&bare, &["insert_coding_gap"]).is_empty(),
        "a Value copied out of the pin is visible to the guard"
    );
    let pinned = parse(
        r#"
        fn replace_coding_region() {
            let saved = HookCarried::pin(host.push_specpdl_root_slot(
                host.visible_variable_value_or_nil(mark),
            ));
            let _ = ConversionRoot::pin(ctx.visible_variable_value_or_nil(other));
            let _ = neovm_value::error::RetainedLispValue::from(already);
        }
        "#,
    );
    assert!(
        carried_read_errors(&pinned, &["replace_coding_region"]).is_empty(),
        "a read nested in a root pin is held"
    );
    let repo = [
        (
            "neovm-edit/src/emacs_core/editing/editfns/mod.rs",
            &["insert_coding_gap", "replace_coding_region"][..],
        ),
        ("neovm-text/src/encoding.rs", &["builtin_coding_region"][..]),
        (
            "neovm-text/src/encoding/mule_destination.rs",
            &["begin"][..],
        ),
    ];
    for (relative, names) in repo {
        let file = parse_repo(relative);
        let violations = carried_read_errors(&file, names);
        assert!(
            violations.is_empty(),
            "{relative} reads a Lisp value outside a root pin: {violations:?}"
        );
    }
}

#[test]
fn cfg_not_test_support_is_scanned_as_shipping() {
    let shipping =
        syn::parse_str::<syn::ItemFn>("#[cfg(not(feature = \"test-support\"))] fn shipping() {}")
            .expect("parse");
    assert!(
        !cfg_is_non_shipping(&shipping.attrs),
        "cfg(not(feature = \"test-support\")) is the shipping arm"
    );
    let hidden = syn::parse_str::<syn::ItemFn>("#[cfg(feature = \"test-support\")] fn hidden() {}")
        .expect("parse");
    assert!(
        cfg_is_non_shipping(&hidden.attrs),
        "cfg(feature = \"test-support\") is absent from a shipping build"
    );
    let any = syn::parse_str::<syn::ItemFn>(
        "#[cfg(any(test, feature = \"test-support\"))] fn either() {}",
    )
    .expect("parse");
    assert!(cfg_is_non_shipping(&any.attrs));
}

#[test]
fn let_bound_get_mut_insert_is_visible_to_the_walker() {
    let source = r#"
        fn sneak() {
            let buf = buffers.get_mut(id).unwrap();
            buf.insert("raw");
            buffers.get_mut(id)?.delete_emacs_byte_range(range);
            current_buffer_mut().replace_lisp_string_with_text_props(text, props);
        }
        macro_rules! hidden {
            ($buffers:expr, $id:expr) => {
                $buffers.get_mut($id).insert("raw");
            };
        }
    "#;
    let hits = get_mut_insert_calls(&parse(source));
    assert!(
        hits.iter().any(|hit| hit.contains("insert")),
        "a let-bound get_mut insert is visible, got {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|hit| hit.contains("delete_emacs_byte_range")),
        "a try-chain mutator is visible, got {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|hit| hit.contains("replace_lisp_string_with_text_props")),
        "current_buffer_mut replace is visible, got {hits:?}"
    );
    assert!(
        hits.iter().any(|hit| hit.contains("macro")),
        "a macro body get_mut insert is visible, got {hits:?}"
    );
    let map_insert = parse(
        r#"
        fn sneak() {
            buffers.get_mut(id).unwrap().insert(key, value);
        }
        "#,
    );
    assert!(
        get_mut_insert_calls(&map_insert).is_empty(),
        "a two-argument map insert is not a buffer edit"
    );
}

#[test]
fn cfg_test_module_and_test_fn_are_not_shipping_edits() {
    let source = r#"
        fn shipping() {
            buffers.get_mut(buffer_id).insert("raw");
        }
        #[cfg(test)]
        mod tests {
            fn hidden() {
                buffers.get_mut(buffer_id).insert("raw");
            }
        }
        #[test]
        fn unit() {
            buffers.get_mut(buffer_id).insert("raw");
        }
    "#;
    let hits = get_mut_insert_calls(&parse(source));
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert!(hits[0].contains("insert"));
}

#[test]
fn parent_test_support_module_is_non_shipping() {
    let parent = parse(
        r#"
        #[cfg(any(test, feature = "test-support"))]
        pub mod test_utils;
        pub mod measurement;
        #[cfg(test)]
        #[path = "../build_support/upper_snapshots.rs"]
        pub(crate) mod upper_snapshots_build_support;
        "#,
    );
    let declarer = "neovm-eval/src/lib.rs";
    assert_eq!(
        module_declaration_is_non_shipping(
            &parent,
            "test_utils",
            "neovm-eval/src/test_utils.rs",
            declarer,
        ),
        Some(true)
    );
    assert_eq!(
        module_declaration_is_non_shipping(
            &parent,
            "measurement",
            "neovm-eval/src/measurement.rs",
            declarer,
        ),
        Some(false)
    );
    assert_eq!(
        module_declaration_is_non_shipping(
            &parent,
            "upper_snapshots_build_support",
            "neovm-eval/build_support/upper_snapshots.rs",
            declarer,
        ),
        Some(true)
    );
    assert_eq!(
        module_declaration_is_non_shipping(&parent, "absent", "neovm-eval/src/absent.rs", declarer,),
        None
    );
}

#[test]
fn get_mut_storage_edits_stay_inside_the_buffer_module() {
    let mut violations = Vec::new();
    for (rel, source) in production_sources_mentioning(&["get_mut", "current_buffer_mut"]) {
        if rel.ends_with("modification_lease_guard_test.rs")
            || rel.contains("neovm-edit/src/buffer/")
            || rel.contains("/benches/")
            || rel.contains("/tests/")
            || rel.ends_with("_test.rs")
        {
            continue;
        }
        if !source.contains(".insert")
            && !source.contains("delete_emacs_byte_range")
            && !source.contains("replace_emacs_byte_range_lisp_string")
            && !source.contains("replace_lisp_string_with_text_props")
        {
            continue;
        }
        if source_file_is_non_shipping_module(&rel) {
            continue;
        }
        let file = syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {rel}: {error}"));
        for hit in get_mut_insert_calls(&file) {
            violations.push(format!("{rel} {hit}"));
        }
    }
    assert!(
        violations.is_empty(),
        "storage edit through get_mut outside crate::buffer: {violations:?}"
    );
}

#[test]
fn buffer_mutators_stay_inside_the_buffer_module() {
    let mut violations = Vec::new();
    for (rel, source) in production_sources_mentioning(BUFFER_MUTATORS) {
        // Benches compile with the test-support feature, where these methods
        // are public. A shipping lib build does not.
        if rel.contains("neovm-edit/src/buffer/")
            || rel.contains("/benches/")
            || source_file_is_non_shipping_module(&rel)
        {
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

const SKIP_VARIANTS: &[&str] = &[
    "CodeConversionWork",
    "FileReplace",
    "PreparedFile",
    "AutoCodingProbe",
    "MessageLog",
    "EchoArea",
    "Minibuffer",
    "ProcessStatus",
    "CallProcess",
    "HookInhibited",
    "ReplaceMatch",
    "PrintOutput",
    "MultibyteConversion",
    "CodingContinuation",
    "BufferReset",
];

const SKIP_DOORS: &[&str] = &[
    "clear_code_conversion_work",
    "replace_code_conversion_work_lisp",
    "delete_code_conversion_work_bytes",
    "insert_code_conversion_work_lisp",
    "delete_file_replace_unhooked",
    "insert_file_replace_unhooked",
    "insert_prepared_file_storage",
    "delete_auto_coding_probe",
    "insert_message_log_text",
    "delete_message_log_measured",
    "insert_message_log_lisp",
    "clear_echo_area",
    "replace_echo_area_lisp",
    "clear_minibuffer_contents",
    "install_minibuffer_prompt",
    "insert_minibuffer_initial",
    "insert_process_status_before_markers",
    "delete_call_process_region",
    "insert_hook_inhibited_lisp",
    "replace_match_continuation",
    "insert_print_newline",
    "insert_print_char",
    "replace_multibyte_conversion_storage",
    "delete_coding_continuation",
    "replace_coding_continuation",
];

/// Production files that may name a skip door. A new caller fails
/// `skip_owner_calls_stay_on_the_allowlist`.
const SKIP_DOOR_CALLERS: &[&str] = &[
    "neovm-edit/src/buffer/skip_owners.rs",
    "neovm-edit/src/buffer/manager_view.rs",
    "neovm-text/src/encoding/mule_destination.rs",
    "neovm-text/src/code_conversion_workspace.rs",
    "neovm-system/src/emacs_core/system/process/builtins.rs",
    "neovm-system/src/emacs_core/system/fileio/mod.rs",
    "neovm-system/src/emacs_core/system/callproc/mod.rs",
    "neovm-eval/src/emacs_core/runtime/eval/context_api.rs",
    "neovm-core/src/emacs_core/commands/buffer_ops/mod.rs",
    "neovm-core/src/emacs_core/commands/minibuffer/mod.rs",
    "neovm-core/src/emacs_core/commands/minibuffer/window_state.rs",
    "neovm-eval/src/emacs_core/lisp/native/builtins/misc_pure.rs",
    "neovm-eval/src/emacs_core/lisp/native/builtins/misc_eval.rs",
    "neovm-eval/src/emacs_core/lisp/native/builtins/treesit.rs",
    "neovm-eval/src/emacs_core/lisp/native/builtins/search.rs",
];

fn skip_before_change_variants(file: &syn::File) -> Vec<String> {
    let mut found = Vec::new();
    for item in &file.items {
        let syn::Item::Enum(item) = item else {
            continue;
        };
        if item.ident != "SkipBeforeChange" {
            continue;
        }
        assert!(
            is_pub_in_buffer(&item.vis),
            "SkipBeforeChange is {}, not pub(in crate::buffer)",
            visibility_label(&item.vis)
        );
        for variant in &item.variants {
            found.push(variant.ident.to_string());
        }
    }
    found.sort();
    found
}

const GET_MUT_EDITS: &[&str] = &[
    "insert",
    "delete_emacs_byte_range",
    "replace_emacs_byte_range_lisp_string",
    "replace_lisp_string_with_text_props",
];

fn get_mut_insert_calls(file: &syn::File) -> Vec<String> {
    let mut scan = GetMutInsert {
        scopes: Vec::new(),
        hits: Vec::new(),
    };
    scan.visit_file(file);
    scan.hits
}

struct GetMutInsert {
    scopes: Vec<HashMap<String, bool>>,
    hits: Vec<String>,
}

impl GetMutInsert {
    fn record_pat(&mut self, pat: &syn::Pat, insert_ok: bool) {
        let Some(scope) = self.scopes.last_mut() else {
            return;
        };
        let mut names = HashMap::new();
        PatIdents(&mut names).visit_pat(pat);
        for name in names.into_keys() {
            scope.insert(name, insert_ok);
        }
    }

    fn lookup(&self, name: &str) -> Option<bool> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }
}

struct PatIdents<'a>(&'a mut HashMap<String, ()>);

impl Visit<'_> for PatIdents<'_> {
    fn visit_pat_ident(&mut self, pat: &syn::PatIdent) {
        self.0.insert(pat.ident.to_string(), ());
    }
}

impl<'ast> Visit<'ast> for GetMutInsert {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if cfg_is_non_shipping(&module.attrs) {
            return;
        }
        visit::visit_item_mod(self, module);
    }

    fn visit_item_fn(&mut self, func: &'ast syn::ItemFn) {
        if cfg_is_non_shipping(&func.attrs) || is_rust_test(&func.attrs) {
            return;
        }
        self.scopes.push(HashMap::new());
        visit::visit_item_fn(self, func);
        self.scopes.pop();
    }

    fn visit_impl_item_fn(&mut self, method: &'ast syn::ImplItemFn) {
        if cfg_is_non_shipping(&method.attrs) || is_rust_test(&method.attrs) {
            return;
        }
        self.scopes.push(HashMap::new());
        visit::visit_impl_item_fn(self, method);
        self.scopes.pop();
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.scopes.push(HashMap::new());
        visit::visit_block(self, block);
        self.scopes.pop();
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        let insert_ok = local
            .init
            .as_ref()
            .and_then(|init| buffer_mut_origin(init.expr.as_ref(), |name| self.lookup(name)));
        if let Some(insert_ok) = insert_ok {
            self.record_pat(&local.pat, insert_ok);
        }
        visit::visit_local(self, local);
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        if let syn::Expr::Let(binder) = expr {
            let insert_ok = buffer_mut_origin(&binder.expr, |name| self.lookup(name));
            if let Some(insert_ok) = insert_ok {
                self.record_pat(&binder.pat, insert_ok);
            }
        }
        visit::visit_expr(self, expr);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if GET_MUT_EDITS.iter().any(|name| call.method == name)
            && let Some(insert_ok) = buffer_mut_origin(&call.receiver, |name| self.lookup(name))
            && (call.method != "insert" || (insert_ok && call.args.len() == 1))
        {
            self.hits
                .push(format!("{} on get_mut/current_buffer_mut", call.method));
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_item_macro(&mut self, mac: &'ast syn::ItemMacro) {
        if cfg_is_non_shipping(&mac.attrs) {
            return;
        }
        note_macro_storage_edit(&mac.mac.tokens.to_string(), &mut self.hits);
    }

    fn visit_expr_macro(&mut self, mac: &'ast syn::ExprMacro) {
        note_macro_storage_edit(&mac.mac.tokens.to_string(), &mut self.hits);
        visit::visit_expr_macro(self, mac);
    }
}

fn note_macro_storage_edit(text: &str, hits: &mut Vec<String>) {
    let borrowed = text.contains("get_mut") || text.contains("current_buffer_mut");
    if !borrowed {
        return;
    }
    for name in GET_MUT_EDITS {
        if text
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|word| word == *name)
        {
            hits.push(format!("macro {name}"));
        }
    }
}

/// `Some(insert_ok)` when `expr` is a buffer from `get_mut` or
/// `current_buffer_mut`, including `?` and `unwrap`. `insert_ok` is false
/// for a `get_mut` whose receiver does not mention a buffer, so a map's
/// `get_mut().insert` is left alone.
fn buffer_mut_origin(
    expr: &syn::Expr,
    lookup: impl Fn(&str) -> Option<bool> + Copy,
) -> Option<bool> {
    match expr {
        syn::Expr::MethodCall(call) if call.method == "get_mut" => {
            Some(expr_mentions_buffer(&call.receiver))
        }
        syn::Expr::MethodCall(call) if call.method == "current_buffer_mut" => Some(true),
        syn::Expr::Call(call) => match path_last(&call.func).as_deref() {
            Some("current_buffer_mut") => Some(true),
            Some("get_mut") => Some(call.args.first().is_some_and(expr_mentions_buffer)),
            _ => None,
        },
        syn::Expr::MethodCall(call)
            if call.method == "unwrap" || call.method == "expect" || call.method == "as_mut" =>
        {
            buffer_mut_origin(&call.receiver, lookup)
        }
        syn::Expr::Try(inner) => buffer_mut_origin(&inner.expr, lookup),
        syn::Expr::Paren(inner) => buffer_mut_origin(&inner.expr, lookup),
        syn::Expr::Group(inner) => buffer_mut_origin(&inner.expr, lookup),
        syn::Expr::Reference(inner) => buffer_mut_origin(&inner.expr, lookup),
        syn::Expr::Path(path) => {
            let name = path.path.segments.last()?.ident.to_string();
            lookup(&name)
        }
        _ => None,
    }
}

fn expr_mentions_buffer(expr: &syn::Expr) -> bool {
    struct Scan(bool);
    impl Visit<'_> for Scan {
        fn visit_ident(&mut self, ident: &syn::Ident) {
            if ident.to_string().to_ascii_lowercase().contains("buffer") {
                self.0 = true;
            }
        }
    }
    let mut scan = Scan(false);
    scan.visit_expr(expr);
    scan.0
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

/// `Some(true)` when a parent `mod` item loads `file_rel` only in a
/// non-shipping build. `Some(false)` when that item is shipping. `None`
/// when this file does not declare it.
fn module_declaration_is_non_shipping(
    file: &syn::File,
    stem: &str,
    file_rel: &str,
    declarer: &str,
) -> Option<bool> {
    for item in &file.items {
        let syn::Item::Mod(module) = item else {
            continue;
        };
        if !module_item_loads_file(module, stem, file_rel, declarer) {
            continue;
        }
        return Some(cfg_is_non_shipping(&module.attrs));
    }
    None
}

fn path_attribute_file(attr: &syn::Attribute) -> Option<String> {
    if !attr.path().is_ident("path") {
        return None;
    }
    let syn::Meta::NameValue(name) = &attr.meta else {
        return None;
    };
    let syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Str(text),
        ..
    }) = &name.value
    else {
        return None;
    };
    Some(text.value())
}

fn module_item_loads_file(
    module: &syn::ItemMod,
    stem: &str,
    file_rel: &str,
    declarer: &str,
) -> bool {
    if let Some(path_lit) = module.attrs.iter().find_map(path_attribute_file) {
        let base = Path::new(declarer).parent().unwrap_or(Path::new(""));
        return normalize_rel(&base.join(path_lit)) == normalize_rel(Path::new(file_rel));
    }
    // An inline `mod name { ... }` does not load `name.rs`.
    if module.content.is_some() || module.ident != stem {
        return false;
    }
    conventional_module_file(declarer, stem) == normalize_rel(Path::new(file_rel))
}

fn conventional_module_file(declarer: &str, stem: &str) -> String {
    let declarer = Path::new(declarer);
    let parent = declarer.parent().unwrap_or(Path::new(""));
    let dir = match declarer.file_stem().and_then(|name| name.to_str()) {
        Some("lib" | "mod") => parent.to_path_buf(),
        Some(name) => parent.join(name),
        None => parent.to_path_buf(),
    };
    normalize_rel(&dir.join(format!("{stem}.rs")))
}

fn normalize_rel(path: &Path) -> String {
    let mut out = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::Normal(name) => out.push(name.to_string_lossy().into_owned()),
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {}
        }
    }
    out.join("/")
}

/// The file's parent `mod` is `cfg(test)` or `cfg(any(test, feature = "test-support"))`.
/// The file itself is absent from a shipping build, so a `get_mut().insert`
/// inside it is not a shipping edit.
fn source_file_is_non_shipping_module(rel: &str) -> bool {
    let path = Path::new(rel);
    let Some(stem) = path.file_stem().and_then(|name| name.to_str()) else {
        return false;
    };
    if stem == "lib" || stem == "mod" {
        return false;
    }
    let Some(dir) = path.parent() else {
        return false;
    };
    let mut candidates = vec![dir.join("lib.rs"), dir.join("mod.rs")];
    if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) {
        let mut sibling = parent.join(name);
        sibling.set_extension("rs");
        candidates.push(sibling);
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    for candidate in candidates {
        let Ok(source) = std::fs::read_to_string(root.join(&candidate)) else {
            continue;
        };
        let Ok(file) = syn::parse_file(&source) else {
            continue;
        };
        let declarer = normalize_rel(&candidate);
        if let Some(non_shipping) = module_declaration_is_non_shipping(&file, stem, rel, &declarer)
        {
            return non_shipping;
        }
    }
    false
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

fn private_minted_fns(file: &syn::File) -> usize {
    let mut private = 0;
    let mut public = 0;
    walk_free_fns(&file.items, &mut |func| {
        if func.sig.ident != "minted" {
            return;
        }
        if matches!(func.vis, syn::Visibility::Inherited) {
            private += 1;
        } else {
            public += 1;
        }
    });
    if public == 0 { private } else { 0 }
}

fn walk_free_fns<'a>(items: &'a [syn::Item], visit: &mut dyn FnMut(&'a syn::ItemFn)) {
    for item in items {
        match item {
            syn::Item::Fn(func) => visit(func),
            syn::Item::Mod(module) => {
                if let Some((_, nested)) = &module.content {
                    walk_free_fns(nested, visit);
                }
            }
            _ => {}
        }
    }
}

fn mentions_ident(file: &syn::File, name: &str) -> bool {
    struct Scan<'a> {
        name: &'a str,
        found: bool,
    }
    impl Visit<'_> for Scan<'_> {
        fn visit_ident(&mut self, ident: &syn::Ident) {
            if ident == self.name {
                self.found = true;
            }
        }
    }
    let mut scan = Scan { name, found: false };
    scan.visit_file(file);
    scan.found
}

fn is_pub_in_buffer(vis: &syn::Visibility) -> bool {
    let syn::Visibility::Restricted(restricted) = vis else {
        return false;
    };
    let names: Vec<_> = restricted
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    names == ["crate", "buffer"]
}

fn input_mentions_permit(arg: &syn::FnArg) -> bool {
    input_type_mentions(arg, "ModificationPermit")
}

fn input_type_mentions(arg: &syn::FnArg, name: &str) -> bool {
    let syn::FnArg::Typed(pat) = arg else {
        return false;
    };
    type_mentions(&pat.ty, name)
}

fn type_mentions(ty: &syn::Type, name: &str) -> bool {
    struct Scan<'a> {
        name: &'a str,
        found: bool,
    }
    impl Visit<'_> for Scan<'_> {
        fn visit_path(&mut self, path: &syn::Path) {
            if path
                .segments
                .last()
                .is_some_and(|seg| seg.ident == self.name)
            {
                self.found = true;
            }
            visit::visit_path(self, path);
        }
    }
    let mut scan = Scan { name, found: false };
    scan.visit_type(ty);
    scan.found
}

fn raw_value_fields(file: &syn::File, names: &[&str]) -> Vec<String> {
    let mut hits = Vec::new();
    walk_structs(&file.items, &mut |item| {
        let name = item.ident.to_string();
        if !names.iter().any(|expect| name == *expect) {
            return;
        }
        let syn::Fields::Named(fields) = &item.fields else {
            return;
        };
        for field in &fields.named {
            if type_mentions(&field.ty, "Value") {
                let field_name = field
                    .ident
                    .as_ref()
                    .map(|ident| ident.to_string())
                    .unwrap_or_else(|| "_".to_string());
                hits.push(format!("{name}.{field_name}"));
            }
        }
    });
    hits
}

fn walk_structs<'a>(items: &'a [syn::Item], visit: &mut dyn FnMut(&'a syn::ItemStruct)) {
    for item in items {
        match item {
            syn::Item::Struct(item) => visit(item),
            syn::Item::Mod(module) => {
                if let Some((_, nested)) = &module.content {
                    walk_structs(nested, visit);
                }
            }
            _ => {}
        }
    }
}

fn carried_read_errors(file: &syn::File, names: &[&str]) -> Vec<String> {
    let mut hits = Vec::new();
    let mut found = Vec::new();
    walk_named_blocks(&file.items, names, &mut |name, block| {
        found.push(name);
        let mut scan = CarryScan {
            depth: 0,
            hits: Vec::new(),
        };
        scan.visit_block(block);
        hits.append(&mut scan.hits);
    });
    for name in names {
        if !found.iter().any(|found| found == name) {
            hits.push(format!("missing {name}"));
        }
    }
    hits
}

fn walk_named_blocks<'a>(
    items: &'a [syn::Item],
    names: &[&str],
    visit: &mut dyn FnMut(String, &'a syn::Block),
) {
    for item in items {
        match item {
            syn::Item::Fn(func) if names.iter().any(|name| func.sig.ident == name) => {
                visit(func.sig.ident.to_string(), &func.block);
            }
            syn::Item::Impl(item) => {
                for member in &item.items {
                    let syn::ImplItem::Fn(method) = member else {
                        continue;
                    };
                    if names.iter().any(|name| method.sig.ident == name) {
                        visit(method.sig.ident.to_string(), &method.block);
                    }
                }
            }
            syn::Item::Mod(module) => {
                if let Some((_, nested)) = &module.content {
                    walk_named_blocks(nested, names, visit);
                }
            }
            _ => {}
        }
    }
}

struct CarryScan {
    depth: u32,
    hits: Vec<String>,
}

impl<'ast> Visit<'ast> for CarryScan {
    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        let wrap = is_root_wrapper(expr);
        if wrap {
            self.depth += 1;
        }
        if self.depth == 0 && is_visible_variable_read(expr) {
            self.hits
                .push("visible_variable_value_or_nil outside a root pin".to_string());
        }
        visit::visit_expr(self, expr);
        if wrap {
            self.depth -= 1;
        }
    }
}

fn is_visible_variable_read(expr: &syn::Expr) -> bool {
    matches!(expr, syn::Expr::MethodCall(call) if call.method == "visible_variable_value_or_nil")
}

fn is_root_wrapper(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::MethodCall(call) => call.method == "push_specpdl_root_slot",
        syn::Expr::Call(call) => {
            let syn::Expr::Path(path) = call.func.as_ref() else {
                return false;
            };
            let names: Vec<_> = path
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            let Some(last) = names.last().map(String::as_str) else {
                return false;
            };
            match last {
                "pin" => names
                    .iter()
                    .any(|name| name == "HookCarried" || name == "ConversionRoot"),
                "from" => names.iter().any(|name| name == "RetainedLispValue"),
                _ => false,
            }
        }
        _ => false,
    }
}
