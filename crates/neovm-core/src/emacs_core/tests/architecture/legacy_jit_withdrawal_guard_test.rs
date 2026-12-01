//! Architecture guard for E8-P clause C5 (`legacy_jit_withdrawn` consumer ratchet).
//!
//! C5 (E4-VM-EXECUTOR-BRIEF.md:57, E8P-CONTRACT.md §C5): once a live parallel era
//! opens, legacy serial JIT compilation and entry are permanently withdrawn for
//! the session (`World::legacy_jit_withdrawn`, `world.rs:226/:1791`).
//!
//! This guard ratchets two halves across all production source files:
//! 1. Every production call to any of the five legacy serial JIT entry seams in
//!    `jit/cache.rs` (`try_run_compiled`, `run_armed_leaf`, `arm_leaf_slot`,
//!    `try_run_osr_probe`, `resolve_spec_call_leaf`) may appear ONLY inside its
//!    enumerated allowlisted caller functions.
//! 2. Every outer dispatch caller (`apply.rs` / `vm.rs`) AND every one of the
//!    five fail-closed entry seams in `jit/cache.rs` must reference
//!    `legacy_jit_withdrawn` in its function body, preventing silent bypasses
//!    or removal of fail-closed assertions.

use std::collections::BTreeSet;
use std::path::Path;

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

struct LegacyJitSeam {
    name: &'static str,
    definition: (&'static str, &'static str),
    callers: &'static [(&'static str, &'static str)],
}

const LEGACY_JIT_SEAMS: &[LegacyJitSeam] = &[
    LegacyJitSeam {
        name: "try_run_compiled",
        definition: ("emacs_core/runtime/jit/cache.rs", "try_run_compiled"),
        callers: &[
            (
                "emacs_core/runtime/eval/apply.rs",
                "execute_bytecode_call_dispatched",
            ),
            (
                "emacs_core/runtime/eval/apply.rs",
                "dispatch_bytecode_call_from_stack",
            ),
            // `#[doc(hidden)]` Linux AOT selftest entry points in `jit/aot.rs`
            // (each constructs its own fresh serial `Context`, never reachable
            // from Lisp execution or an open parallel era).
            (
                "emacs_core/runtime/jit/aot.rs",
                "testkit_call_bearing_selftest",
            ),
            (
                "emacs_core/runtime/jit/aot.rs",
                "testkit_baseline_aot_selftest",
            ),
            (
                "emacs_core/runtime/jit/aot.rs",
                "testkit_baseline_deep_rawslot_deopt_selftest",
            ),
            (
                "emacs_core/runtime/jit/aot.rs",
                "testkit_callbuiltinsym_aot_selftest",
            ),
            ("emacs_core/runtime/jit/aot.rs", "cbsym_aot_serve_and_check"),
            (
                "emacs_core/runtime/jit/aot.rs",
                "testkit_baseline_op_symbol_reloc_selftest",
            ),
            ("emacs_core/runtime/jit/aot.rs", "testkit_spec_aot_selftest"),
            (
                "emacs_core/runtime/jit/aot.rs",
                "testkit_pgo_roundtrip_selftest",
            ),
            (
                "emacs_core/runtime/jit/aot.rs",
                "testkit_pgo_drain_selftest",
            ),
        ],
    },
    LegacyJitSeam {
        name: "run_armed_leaf",
        definition: ("emacs_core/runtime/jit/cache.rs", "run_armed_leaf"),
        callers: &[
            ("emacs_core/runtime/eval/apply.rs", "execute_bytecode_call"),
            (
                "emacs_core/runtime/eval/apply.rs",
                "execute_bytecode_call_1",
            ),
            (
                "emacs_core/runtime/eval/apply.rs",
                "execute_bytecode_call_2",
            ),
            (
                "emacs_core/runtime/eval/apply.rs",
                "dispatch_bytecode_call_from_stack",
            ),
        ],
    },
    LegacyJitSeam {
        name: "arm_leaf_slot",
        definition: ("emacs_core/runtime/jit/cache.rs", "arm_leaf_slot"),
        callers: &[
            (
                "emacs_core/runtime/eval/apply.rs",
                "execute_bytecode_call_dispatched",
            ),
            (
                "emacs_core/runtime/eval/apply.rs",
                "dispatch_bytecode_call_from_stack",
            ),
        ],
    },
    LegacyJitSeam {
        name: "try_run_osr_probe",
        definition: ("emacs_core/runtime/jit/cache.rs", "try_run_osr_probe"),
        callers: &[
            ("emacs_core/runtime/jit/cache.rs", "try_run_osr"),
            ("emacs_core/runtime/bytecode/vm.rs", "osr_transfer"),
        ],
    },
    LegacyJitSeam {
        name: "resolve_spec_call_leaf",
        definition: ("emacs_core/runtime/jit/cache.rs", "resolve_spec_call_leaf"),
        callers: &[
            (
                "emacs_core/runtime/jit/cache.rs",
                "resolve_compiled_leaf_ptr",
            ),
            (
                "emacs_core/runtime/bytecode/vm.rs",
                "call_armed_callee_native",
            ),
        ],
    },
];

/// Functions whose production body must directly check or assert
/// `legacy_jit_withdrawn()` (all 5 outer `apply.rs` bytecode entry seams,
/// `vm.rs`'s `from_context` / `dispatch_bytecode_tier` / interpreter call
/// resolution, and all 5 fail-closed `cache.rs` entry assertions).
const REQUIRED_WITHDRAWN_CHECKS: &[(&str, &str)] = &[
    ("emacs_core/runtime/eval/apply.rs", "execute_bytecode_call"),
    (
        "emacs_core/runtime/eval/apply.rs",
        "execute_bytecode_call_dispatched",
    ),
    (
        "emacs_core/runtime/eval/apply.rs",
        "execute_bytecode_call_1",
    ),
    (
        "emacs_core/runtime/eval/apply.rs",
        "execute_bytecode_call_2",
    ),
    (
        "emacs_core/runtime/eval/apply.rs",
        "dispatch_bytecode_call_from_stack",
    ),
    ("emacs_core/runtime/bytecode/vm.rs", "from_context"),
    (
        "emacs_core/runtime/bytecode/vm.rs",
        "dispatch_bytecode_tier",
    ),
    ("emacs_core/runtime/jit/cache.rs", "try_run_osr_probe"),
    ("emacs_core/runtime/jit/cache.rs", "try_run_compiled"),
    ("emacs_core/runtime/jit/cache.rs", "run_armed_leaf"),
    ("emacs_core/runtime/jit/cache.rs", "arm_leaf_slot"),
    ("emacs_core/runtime/jit/cache.rs", "resolve_spec_call_leaf"),
];

fn cfg_is_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) => {
            list.path.is_ident("all")
                && list
                    .parse_args_with(
                        syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                    )
                    .is_ok_and(|predicates| predicates.iter().any(cfg_is_test))
        }
        syn::Meta::NameValue(_) => false,
    }
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attribute| {
        attribute.path().is_ident("test")
            || (attribute.path().is_ident("cfg")
                && attribute
                    .parse_args::<syn::Meta>()
                    .is_ok_and(|meta| cfg_is_test(&meta)))
    })
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn impl_item_attrs(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(item) => &item.attrs,
        syn::ImplItem::Fn(item) => &item.attrs,
        syn::ImplItem::Type(item) => &item.attrs,
        syn::ImplItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn trait_item_attrs(item: &syn::TraitItem) -> &[syn::Attribute] {
    match item {
        syn::TraitItem::Const(item) => &item.attrs,
        syn::TraitItem::Fn(item) => &item.attrs,
        syn::TraitItem::Type(item) => &item.attrs,
        syn::TraitItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

#[derive(Debug)]
struct SeamCallSite {
    line: usize,
    seam: String,
    enclosing: Option<String>,
}

#[derive(Default)]
struct LegacyJitScan {
    calls: Vec<SeamCallSite>,
    withdrawn_checked_fns: BTreeSet<String>,
    functions: Vec<String>,
}

impl LegacyJitScan {
    fn mark_withdrawn_checked(&mut self) {
        if let Some(current) = self.functions.last() {
            self.withdrawn_checked_fns.insert(current.clone());
        }
    }
}

impl<'ast> Visit<'ast> for LegacyJitScan {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if !test_only(item_attrs(item)) {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if !test_only(impl_item_attrs(item)) {
            visit::visit_impl_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if !test_only(trait_item_attrs(item)) {
            visit::visit_trait_item(self, item);
        }
    }

    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        self.functions.push(function.sig.ident.to_string());
        visit::visit_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_impl_item_fn(&mut self, function: &'ast syn::ImplItemFn) {
        self.functions.push(function.sig.ident.to_string());
        visit::visit_impl_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_trait_item_fn(&mut self, function: &'ast syn::TraitItemFn) {
        self.functions.push(function.sig.ident.to_string());
        visit::visit_trait_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func
            && let Some(segment) = path.path.segments.last()
            && let Some(seam) = LEGACY_JIT_SEAMS
                .iter()
                .find(|seam| segment.ident == seam.name)
            && self
                .functions
                .last()
                .is_none_or(|enclosing| enclosing != seam.name)
        {
            use syn::spanned::Spanned;
            self.calls.push(SeamCallSite {
                line: call.span().start().line,
                seam: seam.name.to_owned(),
                enclosing: self.functions.last().cloned(),
            });
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "legacy_jit_withdrawn" {
            self.mark_withdrawn_checked();
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        // `assert!(!unsafe { (*ctx).legacy_jit_withdrawn() }, ...)` lives inside
        // macro token streams, which `syn::visit` does not expand automatically.
        if mac.tokens.to_string().contains("legacy_jit_withdrawn") {
            self.mark_withdrawn_checked();
        }
        visit::visit_macro(self, mac);
    }
}

fn scan_source_str(source: &str) -> LegacyJitScan {
    let syntax = syn::parse_file(source).expect("parse source file");
    if syntax.attrs.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .parse_args::<syn::Meta>()
                .is_ok_and(|meta| cfg_is_test(&meta))
    }) {
        return LegacyJitScan::default();
    }
    let mut scan = LegacyJitScan::default();
    scan.visit_file(&syntax);
    scan
}

fn scan_file(path: &Path) -> LegacyJitScan {
    let source = std::fs::read_to_string(path).expect("read source file");
    scan_source_str(&source)
}

fn allowed_call(seam: &LegacyJitSeam, relative: &str, enclosing: Option<&str>) -> bool {
    seam.callers
        .iter()
        .any(|(file, function)| relative == *file && enclosing == Some(*function))
        || (relative == seam.definition.0 && enclosing == Some(seam.definition.1))
}

#[test]
fn c5_legacy_jit_entry_seams_stay_ratcheted_to_withdrawn_checked_callers() {
    let mut offenders = Vec::new();
    let mut observed_callers = BTreeSet::new();
    let mut observed_withdrawn_checks = BTreeSet::new();

    for file in production_source_files() {
        if file.relative.split('/').any(|part| part == "tests") {
            continue;
        }
        let scan = scan_file(&file.path);
        for func in scan.withdrawn_checked_fns {
            observed_withdrawn_checks.insert((file.relative.clone(), func));
        }
        for hit in scan.calls {
            let seam = LEGACY_JIT_SEAMS
                .iter()
                .find(|seam| seam.name == hit.seam)
                .expect("scanner only records known legacy JIT seams");
            if !allowed_call(seam, &file.relative, hit.enclosing.as_deref()) {
                offenders.push(format!(
                    "{}:{}: {} called from {}",
                    file.relative,
                    hit.line,
                    hit.seam,
                    hit.enclosing.as_deref().unwrap_or("<top level>"),
                ));
            } else if let Some(enclosing) = hit.enclosing {
                observed_callers.insert((hit.seam, file.relative.clone(), enclosing));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "C5 breach: unapproved production caller of legacy serial JIT entry seam: {offenders:?}"
    );

    let mut missing_checks = Vec::new();
    for &(file, func) in REQUIRED_WITHDRAWN_CHECKS {
        if !observed_withdrawn_checks.contains(&(file.to_owned(), func.to_owned())) {
            missing_checks.push(format!("{file}::{func}"));
        }
    }
    assert!(
        missing_checks.is_empty(),
        "C5 breach: required legacy_jit_withdrawn check/assertion missing from {missing_checks:?}"
    );

    let mut stale_allowlist = Vec::new();
    for seam in LEGACY_JIT_SEAMS {
        for &(file, func) in seam.callers {
            if !observed_callers.contains(&(seam.name.to_owned(), file.to_owned(), func.to_owned()))
            {
                stale_allowlist.push(format!("{} in {file}::{func}", seam.name));
            }
        }
    }
    assert!(
        stale_allowlist.is_empty(),
        "C5 ratchet drift: stale legacy JIT allowlist entries {stale_allowlist:?}"
    );
}

#[test]
fn c5_guard_flags_planted_bypass_and_removed_withdrawn_check() {
    // 1. Unapproved caller of legacy JIT entry seams is caught.
    let bypass = scan_source_str(
        r#"
        fn sneaky_dispatch(ctx: *mut Context, bc: &ByteCodeFunction) {
            unsafe { try_run_compiled(ctx, bc, Value::NIL, &[]); }
            unsafe { run_armed_leaf(ctx, bc, Value::NIL, ptr, args); }
            unsafe { try_run_osr_probe(ctx, bc, 0, &[], &[]); }
        }
        "#,
    );
    assert_eq!(bypass.calls.len(), 3, "{:?}", bypass.calls);
    for hit in &bypass.calls {
        let seam = LEGACY_JIT_SEAMS
            .iter()
            .find(|s| s.name == hit.seam)
            .expect("known seam");
        assert!(!allowed_call(
            seam,
            "emacs_core/runtime/eval/sneaky.rs",
            hit.enclosing.as_deref()
        ));
    }

    // 2. Removing `legacy_jit_withdrawn()` from a required outer caller or
    //    `cache.rs` assertion is caught.
    let without_guard = scan_source_str(
        r#"
        fn execute_bytecode_call(ctx: &mut Context) { let _ = ctx; }
        fn try_run_compiled(ctx: *mut Context) { let _ = ctx; }
        "#,
    );
    assert!(
        !without_guard
            .withdrawn_checked_fns
            .contains("execute_bytecode_call")
    );
    assert!(
        !without_guard
            .withdrawn_checked_fns
            .contains("try_run_compiled")
    );

    // 3. Both direct method call and `assert!(!(*ctx).legacy_jit_withdrawn())`
    //    are recognized.
    let with_guard = scan_source_str(
        r#"
        fn execute_bytecode_call(ctx: &mut Context) {
            if ctx.legacy_jit_withdrawn() { return; }
        }
        fn try_run_compiled(ctx: *mut Context) {
            assert!(!unsafe { (*ctx).legacy_jit_withdrawn() });
        }
        "#,
    );
    assert!(
        with_guard
            .withdrawn_checked_fns
            .contains("execute_bytecode_call")
    );
    assert!(
        with_guard
            .withdrawn_checked_fns
            .contains("try_run_compiled")
    );
}
