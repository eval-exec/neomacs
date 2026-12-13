//! Architecture guard: `impl Drop` must never invoke `unbind_to*` /
//! `drain_unwind_to`, non-`Drop` `unbind_to(` calls are pinned to an exact
//! allowlist, and the five closure-scoped specpdl guards remain private,
//! `#[must_use]`, and constructible only inside their single closure seam.
//!
//! GNU source contract (`a360712c9d`):
//! - `src/eval.c:3940-3964`: `unbind_to` runs `do_one_unbind` without
//!   suppressing cleanup signals/throws.
//! - `src/eval.c:1423-1460`: `unwind_to_catch` runs `unbind_to` on every
//!   non-local exit (`signal`/`throw`), with cleanup exits superseding the
//!   original exit.

use std::collections::BTreeMap;

use syn::visit::{self, Visit};
use syn::{
    Attribute, ExprCall, ExprMethodCall, ExprStruct, ItemFn, ItemImpl, ItemMod, ItemStruct,
    Visibility,
};

use super::architecture_production_source_roots::production_source_files;
use super::architecture_transmute_guard_test::{item_attributes, test_only};

const FORBIDDEN_DROP_UNBIND_METHODS: &[&str] = &[
    "unbind_to",
    "unbind_to_with_result",
    "unbind_to_with_result_slow",
    "unbind_to_with_generic_result",
    "unbind_to_result",
    "drain_unwind_to",
    "drain_unwind_to_reporting_cleanup_exit",
    "unbind_suffix_to",
    "unbind_suffix_suspending_quit",
];

/// Remaining non-`Drop` production `unbind_to(` call sites.
///
/// Every entry here must have no Lisp result channel or be tracked by an
/// explicit follow-up; adding any new `unbind_to(` call fails this guard.
const ALLOWED_NON_DROP_UNBIND_TO: &[(&str, usize)] = &[
    // Deferred to platform #983 r3 (splitting native_menu_bar into typed
    // shallow/deep closure-scoped entry points).
    (
        "neovm-display/src/emacs_core/display/menu/native_menu_bar.rs",
        1,
    ),
    // Top-level reset boundary with no Lisp caller (`clear_top_level_eval_state`).
    ("neovm-eval/src/emacs_core/runtime/eval/mod.rs", 1),
    // Parallel worker exit after outcome capture (`run_live_owner_thread_body`).
    (
        "neovm-eval/src/emacs_core/runtime/eval/parallel_entry/live_admission.rs",
        1,
    ),
    // Final parallel-owner retire drain (`finish_live_turn_for_retire`).
    (
        "neovm-eval/src/emacs_core/runtime/eval/parallel_entry/thread_control.rs",
        1,
    ),
    // JIT shim parked-panic recovery (`parked_panic.is_some()` branch).
    ("neovm-eval/src/emacs_core/runtime/jit/compile/leaf.rs", 1),
];

struct SealedGuardSpec {
    name: &'static str,
    file_suffix: &'static str,
    seam_fn: &'static str,
}

const SEALED_GUARDS: &[SealedGuardSpec] = &[
    SealedGuardSpec {
        name: "MainJobUnwindGuard",
        file_suffix: "neovm-eval/src/emacs_core/runtime/eval/green/switch.rs",
        seam_fn: "run_within_main_job_guard_result",
    },
    SealedGuardSpec {
        name: "ChangePass",
        file_suffix: "neovm-core/src/emacs_core/commands/window_hooks/redisplay_gnu.rs",
        seam_fn: "with_change_pass",
    },
    SealedGuardSpec {
        name: "MiniDisplaySource",
        file_suffix: "neovm-eval/src/emacs_core/runtime/eval/redisplay_hooks.rs",
        seam_fn: "with_mini_display_source",
    },
    SealedGuardSpec {
        name: "RedisplayTransaction",
        file_suffix: "neovm-eval/src/emacs_core/runtime/eval/redisplay_hooks.rs",
        seam_fn: "with_redisplay_transaction",
    },
    SealedGuardSpec {
        name: "FrameDisplayContextGuard",
        file_suffix: "neovm-display/src/display_evaluation.rs",
        seam_fn: "run_with_frame_display_context",
    },
];

#[derive(Default)]
struct ScanFindings {
    drop_unbind_calls: Vec<String>,
    non_drop_unbind_to_counts: BTreeMap<String, usize>,
    guard_defs: BTreeMap<String, Vec<GuardDefSite>>,
    guard_constructions: BTreeMap<String, Vec<GuardConstructSite>>,
}

struct GuardDefSite {
    file: String,
    enclosing_fns: Vec<String>,
    is_private: bool,
    has_must_use: bool,
}

struct GuardConstructSite {
    file: String,
    enclosing_fns: Vec<String>,
}

struct DropUnbindVisitor<'a> {
    relative: &'a str,
    in_drop_impl: usize,
    fn_stack: Vec<String>,
    findings: &'a mut ScanFindings,
}

fn is_drop_impl(node: &ItemImpl) -> bool {
    node.trait_
        .as_ref()
        .and_then(|(path, _)| path.segments.last())
        .is_some_and(|seg| seg.ident == "Drop")
}

fn has_must_use_attr(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| attr.path().is_ident("must_use"))
}

fn sealed_guard_spec(name: &str) -> Option<&'static SealedGuardSpec> {
    SEALED_GUARDS.iter().find(|spec| spec.name == name)
}

impl<'ast> Visit<'ast> for DropUnbindVisitor<'_> {
    fn visit_item(&mut self, node: &'ast syn::Item) {
        if test_only(item_attributes(node)) {
            return;
        }
        visit::visit_item(self, node);
    }

    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if test_only(&node.attrs) {
            return;
        }
        visit::visit_item_mod(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if test_only(&node.attrs) {
            return;
        }
        self.fn_stack.push(node.sig.ident.to_string());
        visit::visit_item_fn(self, node);
        self.fn_stack.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        if test_only(&node.attrs) {
            return;
        }
        self.fn_stack.push(node.sig.ident.to_string());
        visit::visit_impl_item_fn(self, node);
        self.fn_stack.pop();
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        if test_only(&node.attrs) {
            return;
        }
        let drop_impl = is_drop_impl(node);
        if drop_impl {
            self.in_drop_impl += 1;
        }
        visit::visit_item_impl(self, node);
        if drop_impl {
            self.in_drop_impl -= 1;
        }
    }

    fn visit_item_struct(&mut self, node: &'ast ItemStruct) {
        if test_only(&node.attrs) {
            return;
        }
        let name = node.ident.to_string();
        if sealed_guard_spec(&name).is_some() {
            self.findings
                .guard_defs
                .entry(name)
                .or_default()
                .push(GuardDefSite {
                    file: self.relative.to_string(),
                    enclosing_fns: self.fn_stack.clone(),
                    is_private: matches!(node.vis, Visibility::Inherited),
                    has_must_use: has_must_use_attr(&node.attrs),
                });
        }
        visit::visit_item_struct(self, node);
    }

    fn visit_expr_struct(&mut self, node: &'ast ExprStruct) {
        if let Some(last) = node.path.segments.last() {
            let name = last.ident.to_string();
            if sealed_guard_spec(&name).is_some() {
                self.findings
                    .guard_constructions
                    .entry(name)
                    .or_default()
                    .push(GuardConstructSite {
                        file: self.relative.to_string(),
                        enclosing_fns: self.fn_stack.clone(),
                    });
            }
        }
        visit::visit_expr_struct(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        let method = node.method.to_string();
        if self.in_drop_impl > 0 && FORBIDDEN_DROP_UNBIND_METHODS.contains(&method.as_str()) {
            self.findings.drop_unbind_calls.push(format!(
                "{} (in {}): Drop calls `{method}`",
                self.relative,
                self.fn_stack.join("::")
            ));
        } else if self.in_drop_impl == 0 && method == "unbind_to" {
            *self
                .findings
                .non_drop_unbind_to_counts
                .entry(self.relative.to_string())
                .or_insert(0) += 1;
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        if let syn::Expr::Path(path) = node.func.as_ref()
            && let Some(last) = path.path.segments.last()
        {
            let name = last.ident.to_string();
            if self.in_drop_impl > 0 && FORBIDDEN_DROP_UNBIND_METHODS.contains(&name.as_str()) {
                self.findings.drop_unbind_calls.push(format!(
                    "{} (in {}): Drop calls `{name}`",
                    self.relative,
                    self.fn_stack.join("::")
                ));
            } else if self.in_drop_impl == 0 && name == "unbind_to" {
                *self
                    .findings
                    .non_drop_unbind_to_counts
                    .entry(self.relative.to_string())
                    .or_insert(0) += 1;
            }
        }
        visit::visit_expr_call(self, node);
    }
}

fn scan_source_into(relative: &str, source: &str, findings: &mut ScanFindings) {
    let parsed = syn::parse_file(source)
        .unwrap_or_else(|error| panic!("failed to parse {relative}: {error}"));
    let mut visitor = DropUnbindVisitor {
        relative,
        in_drop_impl: 0,
        fn_stack: Vec::new(),
        findings,
    };
    visitor.visit_file(&parsed);
}

fn check_drop_unbind_violations(findings: &ScanFindings) -> Result<(), Vec<String>> {
    if findings.drop_unbind_calls.is_empty() {
        Ok(())
    } else {
        Err(findings.drop_unbind_calls.clone())
    }
}

fn check_non_drop_unbind_to_allowlist(findings: &ScanFindings) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    let expected: BTreeMap<&str, usize> = ALLOWED_NON_DROP_UNBIND_TO.iter().copied().collect();
    for (file, &count) in &findings.non_drop_unbind_to_counts {
        match expected.get(file.as_str()) {
            Some(&allowed) if allowed == count => {}
            Some(&allowed) => errors.push(format!(
                "{file}: expected {allowed} non-Drop `unbind_to(` call(s), found {count}"
            )),
            None => errors.push(format!(
                "{file}: unallowlisted non-Drop `unbind_to(` call(s): {count}"
            )),
        }
    }
    for (&file, &allowed) in &expected {
        if !findings.non_drop_unbind_to_counts.contains_key(file) {
            errors.push(format!(
                "{file}: stale non-Drop `unbind_to(` allowlist entry (expected {allowed}, found 0)"
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn check_sealed_guards(findings: &ScanFindings) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    for spec in SEALED_GUARDS {
        let defs = findings
            .guard_defs
            .get(spec.name)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if defs.len() != 1 {
            errors.push(format!(
                "{}: expected exactly 1 production definition, found {}",
                spec.name,
                defs.len()
            ));
        }
        for def in defs {
            if !def.file.ends_with(spec.file_suffix) {
                errors.push(format!(
                    "{}: defined in {}, expected {}",
                    spec.name, def.file, spec.file_suffix
                ));
            }
            if !def.is_private {
                errors.push(format!(
                    "{}: definition in {} must be private (not pub/pub(crate)/pub(super))",
                    spec.name, def.file
                ));
            }
            if !def.has_must_use {
                errors.push(format!(
                    "{}: definition in {} must carry #[must_use]",
                    spec.name, def.file
                ));
            }
            if !def.enclosing_fns.iter().any(|f| f == spec.seam_fn) {
                errors.push(format!(
                    "{}: defined in {} (fns {:?}), must be local to closure seam `{}`",
                    spec.name, def.file, def.enclosing_fns, spec.seam_fn
                ));
            }
        }

        let constructions = findings
            .guard_constructions
            .get(spec.name)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if constructions.is_empty() {
            errors.push(format!(
                "{}: expected at least 1 construction inside `{}`",
                spec.name, spec.seam_fn
            ));
        }
        for site in constructions {
            if !site.file.ends_with(spec.file_suffix)
                || !site.enclosing_fns.iter().any(|f| f == spec.seam_fn)
            {
                errors.push(format!(
                    "{}: constructed in {} (fns {:?}), only `{}` in {} may construct it",
                    spec.name, site.file, site.enclosing_fns, spec.seam_fn, spec.file_suffix
                ));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[test]
fn architecture_drop_never_calls_unbind_to_and_guards_are_closure_sealed() {
    let mut findings = ScanFindings::default();
    for file in production_source_files() {
        if file.is_test_path() {
            continue;
        }
        let source = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.path.display()));
        scan_source_into(&file.workspace_relative(), &source, &mut findings);
    }

    if let Err(violations) = check_drop_unbind_violations(&findings) {
        panic!(
            "production `impl Drop` must never call unbind_to*/drain_unwind_to:\n{}",
            violations.join("\n")
        );
    }
    if let Err(violations) = check_non_drop_unbind_to_allowlist(&findings) {
        panic!(
            "production non-Drop `unbind_to(` allowlist mismatch:\n{}",
            violations.join("\n")
        );
    }
    if let Err(violations) = check_sealed_guards(&findings) {
        panic!(
            "closure-scoped specpdl guard sealing violations:\n{}",
            violations.join("\n")
        );
    }
}

#[test]
fn architecture_drop_unbind_guard_must_fail_on_unbind_inside_drop() {
    let mut findings = ScanFindings::default();
    scan_source_into(
        "crates/neovm-eval/src/synthetic.rs",
        r#"
        struct BadGuard<'a> { ctx: &'a mut Context }
        impl Drop for BadGuard<'_> {
            fn drop(&mut self) {
                self.ctx.unbind_to(0);
            }
        }
        "#,
        &mut findings,
    );
    let err = check_drop_unbind_violations(&findings)
        .expect_err("Drop calling unbind_to must fail the guard");
    assert!(err[0].contains("Drop calls `unbind_to`"), "got: {err:?}");

    let mut findings_with_res = ScanFindings::default();
    scan_source_into(
        "crates/neovm-eval/src/synthetic.rs",
        r#"
        struct BadGuard2<'a> { ctx: &'a mut Context }
        impl Drop for BadGuard2<'_> {
            fn drop(&mut self) {
                let _ = self.ctx.unbind_to_with_result(0, Ok(Value::NIL));
            }
        }
        "#,
        &mut findings_with_res,
    );
    let err = check_drop_unbind_violations(&findings_with_res)
        .expect_err("Drop calling unbind_to_with_result must fail the guard");
    assert!(
        err[0].contains("Drop calls `unbind_to_with_result`"),
        "got: {err:?}"
    );
}

#[test]
fn architecture_drop_unbind_guard_must_fail_on_unallowlisted_non_drop_unbind_to() {
    let mut findings = ScanFindings::default();
    scan_source_into(
        "neovm-eval/src/new_caller.rs",
        r#"
        fn sneak(ctx: &mut Context) {
            ctx.unbind_to(0);
        }
        "#,
        &mut findings,
    );
    let err = check_non_drop_unbind_to_allowlist(&findings)
        .expect_err("unallowlisted non-Drop unbind_to must fail the guard");
    assert!(
        err.iter()
            .any(|msg| msg.contains("neovm-eval/src/new_caller.rs")),
        "got: {err:?}"
    );
}

#[test]
fn architecture_drop_unbind_guard_must_fail_on_exposed_or_forged_sealed_guard() {
    let mut findings = ScanFindings::default();
    scan_source_into(
        "neovm-core/src/emacs_core/commands/window_hooks/redisplay_gnu.rs",
        r#"
        pub(crate) struct ChangePass<'a> { eval: &'a mut Context }
        fn bypass(eval: &mut Context) {
            let _g = ChangePass { eval };
        }
        "#,
        &mut findings,
    );
    let err = check_sealed_guards(&findings)
        .expect_err("exposed or externally constructed sealed guard must fail");
    assert!(
        err.iter().any(|msg| msg.contains("must be private")),
        "got: {err:?}"
    );
    assert!(
        err.iter().any(|msg| msg.contains("must carry #[must_use]")),
        "got: {err:?}"
    );
    assert!(
        err.iter()
            .any(|msg| msg.contains("only `with_change_pass`")),
        "got: {err:?}"
    );
}
