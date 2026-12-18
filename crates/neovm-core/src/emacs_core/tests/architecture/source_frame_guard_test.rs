//! Source cons-frame operations stay inside their lifetime owner. Native,
//! apply and bytecode frames retain independent, enumerated entry points.

use std::collections::BTreeMap;

use proc_macro2::{Ident, TokenStream, TokenTree};
use syn::ext::IdentExt;
use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const TREE_WALK: &str = "neovm-eval/src/emacs_core/runtime/eval/tree_walk.rs";
const APPLY: &str = "neovm-eval/src/emacs_core/runtime/eval/apply.rs";
const FRAME: &str = "SourceConsFrame";
const OPERANDS: &str = "SourceCallOperands";
const JIT_DISPATCH: &str = "neovm-eval/src/emacs_core/runtime/jit/compile/dispatch.rs";
const JIT_CENSUS: &str = "neovm-eval/src/emacs_core/runtime/jit/compile/dispatch/census.rs";
const SPEC_CALL_BODY: &str = "spec_call_body";
const SPEC_NATIVE_PUSH: &str = "push_backtrace_frame_from_native_args";

/// (Operation, file, inherent impl, caller).
const RAW_SOURCE_SITES: &[(&str, &str, &str, &str)] = &[
    ("push_unevalled_form_frame", TREE_WALK, FRAME, "begin"),
    (
        "set_backtrace_args_evalled_bc_span",
        TREE_WALK,
        FRAME,
        "promote",
    ),
    ("retire_cons_frame", TREE_WALK, FRAME, "finish"),
    (
        "retire_cons_frame_slow",
        TREE_WALK,
        "Context",
        "retire_cons_frame",
    ),
    (
        "set_backtrace_args_evalled_bc_span_slow",
        APPLY,
        "Context",
        "set_backtrace_args_evalled_bc_span",
    ),
    (
        "unevalled_form_args",
        APPLY,
        "Context",
        "push_unevalled_form_frame",
    ),
];

const STAGING: &[&str] = &[
    "eval_cons_slow",
    "eval_lambda_call_args_onto_stack",
    "eval_subr_call_args_onto_stack_counted",
    "eval_fixed_subr_call_args_onto_stack",
    "eval_many_subr_call_args_onto_stack",
];

const OTHER_FRAME_PUSHES: &[&str] = &[
    "push_backtrace_frame",
    "push_backtrace_frame_owned",
    "push_backtrace_frame_from_bc_stack",
    "push_oversized_backtrace_frame_from_bc_stack",
    SPEC_NATIVE_PUSH,
    "push_backtrace_frame_from_native_args_grow",
];

const TEST_FRAME_OPERATIONS: &[&str] = &[
    "push_unevalled_backtrace_frame",
    "set_backtrace_args_evalled",
];

/// Callers of evaluated-frame push methods. Creating another owner requires
/// auditing its lifetime and adding its exact file and function here.
const OTHER_FRAME_SITES: &[(&str, &[&str])] = &[
    (
        APPLY,
        &[
            "push_backtrace_frame_from_native_args",
            "push_backtrace_frame_from_native_args_grow",
            "push_backtrace_frame_from_bc_stack",
            "apply_internal",
            "apply_interpreted_closure_funcall_entered",
            "apply_with_frame_function",
            "funcall_general_inner",
            "execute_nmjit_main_dispatch",
            "apply_named_bytecode_inner",
            "apply1_resolved_subr",
            "apply2_resolved_subr",
            "apply1_bytecode",
            "apply2_bytecode_impl",
            "apply_named_callable_by_id",
            "apply_named_callable",
        ],
    ),
    (TREE_WALK, &["eval_cons_slow"]),
    (
        "neovm-eval/src/emacs_core/runtime/eval/assoc_predicate.rs",
        &["apply2_assoc_predicate"],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/eval/callback.rs",
        &["apply_checked_subr"],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/eval/parallel_entry/owner_local.rs",
        &["run_owner_thread_function"],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/eval/signal_dispatch.rs",
        &["dispatch_signal_inner"],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/eval/sort_predicate.rs",
        &[
            "apply2_sort_string_lessp",
            "begin_buffered_native_sort_call",
        ],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/bytecode/resumed_chain.rs",
        &["resume_inner_chain"],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/bytecode/vm.rs",
        &[
            "dispatch_interpreter_stack_call",
            "run_interpreter_driver",
            "call_function_debugged",
            "call_function",
            "call_spec_subr_stack_with_frame",
            "call_apply_native",
            "run_leaf_native_to_native",
            "call_bytecode_from_stack_args",
            "call_function_from_stack_args",
            "call_resolved_builtin_from_stack_args",
            "call_spec_subr_from_bc_stack",
        ],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/bytecode/vm_leaf.rs",
        &["leaf_signalled"],
    ),
    (
        JIT_DISPATCH,
        &["run_screened_fixed_builtin", "neovm_jit_leaf_signal_frame"],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/jit/compile/hof_runtime.rs",
        &["neovm_jit_hof_start", "resume_mapping"],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/jit/compile/shims.rs",
        &["neovm_jit_call"],
    ),
    (
        "neovm-eval/src/emacs_core/runtime/jit/compile/source_slots.rs",
        &["neovm_jit_call_source_spec"],
    ),
];

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("test")
            || (attr.path().is_ident("cfg")
                && attr
                    .parse_args::<Ident>()
                    .is_ok_and(|ident| ident == "test"))
    })
}

fn protected(name: &str) -> bool {
    let name = name.strip_prefix("r#").unwrap_or(name);
    RAW_SOURCE_SITES.iter().any(|site| site.0 == name)
        || STAGING.contains(&name)
        || OTHER_FRAME_PUSHES.contains(&name)
        || TEST_FRAME_OPERATIONS.contains(&name)
        || matches!(name, FRAME | OPERANDS | SPEC_CALL_BODY)
}

fn has_frame_parameter(signature: &syn::Signature) -> bool {
    signature.inputs.iter().any(|input| {
        let syn::FnArg::Typed(arg) = input else {
            return false;
        };
        let syn::Type::Reference(reference) = arg.ty.as_ref() else {
            return false;
        };
        reference.mutability.is_some()
            && matches!(reference.elem.as_ref(), syn::Type::Path(ty) if ty.path.is_ident(FRAME))
    })
}

#[derive(Default)]
struct Scan<'a> {
    file: &'a str,
    owner: Option<String>,
    function: Option<String>,
    module_depth: usize,
    issues: Vec<String>,
    observed: BTreeMap<&'static str, usize>,
}

impl Scan<'_> {
    fn inside(&self, file: &str, owner: &str, function: &str) -> bool {
        self.file == file
            && self.owner.as_deref() == Some(owner)
            && self.function.as_deref() == Some(function)
    }

    fn dispatch(&self) -> bool {
        self.inside(TREE_WALK, "Context", "eval_cons_form")
            || STAGING
                .iter()
                .any(|name| self.inside(TREE_WALK, "Context", name))
    }

    fn reject(&mut self, ident: &Ident, problem: &str) {
        self.issues.push(format!(
            "{}:{}: {ident}: {problem}",
            self.file,
            ident.span().start().line,
        ));
    }

    fn observe(&mut self, operation: &'static str) {
        *self.observed.entry(operation).or_default() += 1;
    }

    fn check_call(&mut self, ident: &Ident) {
        let name = ident.unraw().to_string();
        if let Some(&(operation, file, owner, caller)) =
            RAW_SOURCE_SITES.iter().find(|site| site.0 == name)
        {
            if self.inside(file, owner, caller) {
                self.observe(operation);
            } else {
                self.reject(ident, "raw source-frame operation outside its owner");
            }
        } else if STAGING.contains(&name.as_str()) && !self.dispatch() {
            self.reject(ident, "source staging without the frame owner");
        } else if OTHER_FRAME_PUSHES.contains(&name.as_str())
            && !OTHER_FRAME_SITES.iter().any(|(file, functions)| {
                self.file == *file
                    && self
                        .function
                        .as_deref()
                        .is_some_and(|name| functions.contains(&name))
            })
        {
            self.reject(
                ident,
                "evaluated backtrace push outside an audited frame owner",
            );
        } else if TEST_FRAME_OPERATIONS.contains(&name.as_str()) {
            self.reject(ident, "test-only source-frame operation in production");
        }
    }

    fn check_macro_tokens(&mut self, tokens: TokenStream, spec_call_body: bool) {
        for token in tokens {
            match token {
                TokenTree::Group(group) => self.check_macro_tokens(group.stream(), spec_call_body),
                TokenTree::Ident(ident) if spec_call_body && ident == SPEC_NATIVE_PUSH => {
                    self.observe("spec_call_body native push");
                }
                TokenTree::Ident(ident)
                    if OTHER_FRAME_PUSHES.contains(&ident.unraw().to_string().as_str()) =>
                {
                    self.check_call(&ident);
                }
                TokenTree::Ident(ident) if protected(&ident.to_string()) => {
                    self.reject(
                        &ident,
                        "source-frame authority must stay outside macro tokens",
                    );
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Scan<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !test_only(&item.attrs) {
            self.module_depth += 1;
            visit::visit_item_mod(self, item);
            self.module_depth -= 1;
        }
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if let Some(name) = &item.ident
            && name.unraw() == SPEC_CALL_BODY
        {
            if self.file == JIT_DISPATCH
                && self.function.is_none()
                && self.owner.is_none()
                && self.module_depth == 0
                && item.mac.path.is_ident("macro_rules")
            {
                // Both named shims expand this frame protocol directly. Admit
                // only its existing native push, counted by the repository test.
                self.observe("spec_call_body definition");
                self.check_macro_tokens(item.mac.tokens.clone(), true);
            } else {
                self.reject(
                    name,
                    "spec_call_body definition outside audited module scope",
                );
            }
        } else {
            visit::visit_item_macro(self, item);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if test_only(&item.attrs) {
            return;
        }
        let owner = match item.self_ty.as_ref() {
            syn::Type::Path(ty) if item.trait_.is_none() => {
                ty.path.segments.last().map(|part| part.ident.to_string())
            }
            _ => None,
        };
        let previous = std::mem::replace(&mut self.owner, owner);
        visit::visit_item_impl(self, item);
        self.owner = previous;
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if test_only(&item.attrs) {
            return;
        }
        let previous_owner = self.owner.take();
        let previous_function = self.function.replace(item.sig.ident.to_string());
        visit::visit_item_fn(self, item);
        self.function = previous_function;
        self.owner = previous_owner;
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if test_only(&item.attrs) {
            return;
        }
        let name = item.sig.ident.to_string();
        let previous = self.function.replace(name.clone());
        if (STAGING.contains(&name.as_str()) || self.inside(TREE_WALK, OPERANDS, "finish"))
            && !has_frame_parameter(&item.sig)
        {
            self.reject(
                &item.sig.ident,
                "source staging must take &mut SourceConsFrame",
            );
        }
        visit::visit_impl_item_fn(self, item);
        self.function = previous;
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if item.ident == FRAME
            && (self.file != TREE_WALK || !matches!(item.vis, syn::Visibility::Inherited))
        {
            self.reject(
                &item.ident,
                "SourceConsFrame must be private to the tree walker",
            );
        }
        visit::visit_item_struct(self, item);
    }

    fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
        if let Some(part) = expr.path.segments.last()
            && (part.ident == FRAME
                || (part.ident == "Self" && self.owner.as_deref() == Some(FRAME)))
        {
            if self.inside(TREE_WALK, FRAME, "begin") {
                self.observe("frame literal");
            } else {
                self.reject(&part.ident, "second SourceConsFrame constructor");
            }
        }
        visit::visit_expr_struct(self, expr);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.check_call(&call.method);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(function) = call.func.as_ref()
            && let Some(part) = function.path.segments.last()
        {
            let qualifier = function.path.segments.iter().rev().nth(1);
            if part.ident == "begin"
                && qualifier.is_some_and(|part| {
                    part.ident == FRAME
                        || (part.ident == "Self" && self.owner.as_deref() == Some(FRAME))
                })
            {
                if self.inside(TREE_WALK, "Context", "eval_cons_form") {
                    self.observe("SourceConsFrame::begin");
                } else {
                    self.reject(&part.ident, "SourceConsFrame::begin outside cons entry");
                }
            } else if part.ident == "new" && qualifier.is_some_and(|part| part.ident == OPERANDS) {
                if !self.dispatch() {
                    self.reject(
                        &part.ident,
                        "source operands staged outside source dispatch",
                    );
                }
            } else {
                self.check_call(&part.ident);
            }
            for attr in &call.attrs {
                self.visit_attribute(attr);
            }
            for arg in &call.args {
                self.visit_expr(arg);
            }
        } else {
            visit::visit_expr_call(self, call);
        }
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        for part in &expr.path.segments {
            if protected(&part.ident.to_string()) {
                self.reject(
                    &part.ident,
                    "source-frame operations cannot escape as values",
                );
            }
        }
        visit::visit_expr_path(self, expr);
    }

    fn visit_use_tree(&mut self, tree: &'ast syn::UseTree) {
        let name = match tree {
            syn::UseTree::Name(name) => Some(&name.ident),
            syn::UseTree::Rename(name) => Some(&name.ident),
            syn::UseTree::Path(path) => Some(&path.ident),
            _ => None,
        };
        if let Some(ident) = name
            && protected(&ident.to_string())
        {
            self.reject(
                ident,
                "source-frame authority cannot be imported or renamed",
            );
        }
        visit::visit_use_tree(self, tree);
    }

    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        if let syn::Type::Path(ty) = item.ty.as_ref()
            && let Some(part) = ty.path.segments.last()
            && matches!(part.ident.to_string().as_str(), FRAME | OPERANDS)
        {
            self.reject(
                &part.ident,
                "source-frame authority cannot have a type alias",
            );
        }
        visit::visit_item_type(self, item);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if let Some(part) = mac.path.segments.last()
            && part.ident.unraw() == SPEC_CALL_BODY
        {
            let site = match (self.file, self.function.as_deref()) {
                (JIT_DISPATCH, Some("neovm_jit_call_spec")) => Some("spec_call_body dispatch"),
                (JIT_CENSUS, Some("neovm_jit_call_spec_census")) => Some("spec_call_body census"),
                _ => None,
            };
            if let Some(site) = site
                && self.owner.is_none()
                && self.module_depth == 0
                && mac.path.is_ident(SPEC_CALL_BODY)
            {
                self.observe(site);
            } else {
                self.reject(
                    &part.ident,
                    "spec_call_body must be invoked by an audited shim",
                );
            }
        }
        self.check_macro_tokens(mac.tokens.clone(), false);
        visit::visit_macro(self, mac);
    }
}

fn scan<'a>(file: &'a str, source: &str) -> Scan<'a> {
    let syntax = syn::parse_file(source).unwrap_or_else(|error| panic!("parse {file}: {error}"));
    let mut scanner = Scan {
        file,
        ..Scan::default()
    };
    if !test_only(&syntax.attrs) {
        scanner.visit_file(&syntax);
    }
    scanner
}

#[test]
fn architecture_source_frame_has_one_lifecycle_owner() {
    let mut observed = BTreeMap::new();
    let mut issues = Vec::new();
    for file in production_source_files()
        .into_iter()
        .filter(|file| !file.is_test_path())
    {
        let relative = file.workspace_relative();
        let source = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|error| panic!("read {relative}: {error}"));
        if !source
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
            .any(protected)
        {
            continue;
        }
        let scanner = scan(&relative, &source);
        for (operation, count) in scanner.observed {
            *observed.entry(operation).or_default() += count;
        }
        issues.extend(scanner.issues);
    }

    assert!(issues.is_empty(), "{}", issues.join("\n"));
    let expected: BTreeMap<_, _> = RAW_SOURCE_SITES
        .iter()
        .map(|site| site.0)
        .chain([
            "SourceConsFrame::begin",
            "frame literal",
            "spec_call_body definition",
            "spec_call_body native push",
            "spec_call_body dispatch",
            "spec_call_body census",
        ])
        .map(|operation| (operation, 1))
        .collect();
    assert_eq!(
        observed, expected,
        "each source-frame owner seam must occur once"
    );
}

#[test]
fn architecture_source_frame_guard_rejects_bypasses() {
    for (source, problem) in [
        (
            "impl Context { fn another(&mut self) { SourceConsFrame::begin(self); } }",
            "SourceConsFrame::begin outside cons entry",
        ),
        (
            "impl SourceConsFrame { fn another() -> Self { Self {} } }",
            "second SourceConsFrame constructor",
        ),
        (
            "impl Context { fn eval_lambda_call_args_onto_stack(&mut self, count: usize) {} }",
            "source staging must take &mut SourceConsFrame",
        ),
        (
            "impl Context { fn another(&mut self) { self.eval_cons_slow(); } }",
            "source staging without the frame owner",
        ),
        (
            "impl Context { fn eval_cons_form(&mut self) { self.retire_cons_frame(); } }",
            "raw source-frame operation outside its owner",
        ),
        (
            "macro_rules! retire { ($ctx:expr) => { $ctx.retire_cons_frame() }; }",
            "source-frame authority must stay outside macro tokens",
        ),
        (
            "use crate::Context::retire_cons_frame as retire;",
            "source-frame authority cannot be imported or renamed",
        ),
        (
            "fn another() { let retire = Context::retire_cons_frame; }",
            "source-frame operations cannot escape as values",
        ),
        (
            "fn another(ctx: &mut Context) { ctx.push_backtrace_frame(); }",
            "evaluated backtrace push outside an audited frame owner",
        ),
        (
            "fn another(ctx: &mut Context) { frame!(ctx.push_backtrace_frame()); }",
            "evaluated backtrace push outside an audited frame owner",
        ),
    ] {
        let issues = scan(TREE_WALK, source).issues;
        assert_eq!(issues.len(), 1, "{source}: {issues:?}");
        assert!(issues[0].contains(problem), "{source}: {issues:?}");
    }
}

#[test]
fn architecture_source_frame_guard_checks_other_owners_inside_macro_tokens() {
    let allowed = r#"
        fn neovm_jit_leaf_signal_frame(ctx: &mut Context) {
            frame!({ ctx.push_backtrace_frame_from_native_args(); });
        }
    "#;
    let forbidden = r#"
        fn neovm_jit_leaf_signal_frame(ctx: &mut Context) {
            frame!({ ctx.push_unevalled_form_frame(); });
        }
    "#;
    assert!(scan(JIT_DISPATCH, allowed).issues.is_empty());
    let issues = scan(JIT_DISPATCH, forbidden).issues;
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].contains("source-frame authority must stay outside macro tokens"));
}

#[test]
fn architecture_source_frame_guard_pins_spec_call_macro() {
    let protocol = r#"
        macro_rules! spec_call_body {
            ($ctx:expr) => {{ $ctx.push_backtrace_frame_from_native_args(); }};
        }
        fn neovm_jit_call_spec(ctx: &mut Context) { spec_call_body!(ctx); }
    "#;
    let dispatch = scan(JIT_DISPATCH, protocol);
    assert!(dispatch.issues.is_empty(), "{:?}", dispatch.issues);
    assert_eq!(
        dispatch.observed,
        BTreeMap::from([
            ("spec_call_body definition", 1),
            ("spec_call_body native push", 1),
            ("spec_call_body dispatch", 1),
        ])
    );
    let census = scan(
        JIT_CENSUS,
        "fn neovm_jit_call_spec_census(ctx: &mut Context) { spec_call_body!(ctx); }",
    );
    assert!(census.issues.is_empty(), "{:?}", census.issues);
    assert_eq!(
        census.observed,
        BTreeMap::from([("spec_call_body census", 1)])
    );

    for (source, problem) in [
        (
            "mod elsewhere { macro_rules! spec_call_body { () => {}; } }",
            "definition outside audited module scope",
        ),
        (
            "fn elsewhere() { spec_call_body!(); }",
            "must be invoked by an audited shim",
        ),
        (
            "use super::r#spec_call_body as alternate;",
            "source-frame authority cannot be imported or renamed",
        ),
        (
            "fn neovm_jit_call_spec() { alternate!(spec_call_body!()); }",
            "source-frame authority must stay outside macro tokens",
        ),
        (
            "macro_rules! spec_call_body { ($ctx:expr) => { $ctx.retire_cons_frame(); }; }",
            "source-frame authority must stay outside macro tokens",
        ),
    ] {
        let issues = scan(JIT_DISPATCH, source).issues;
        assert_eq!(issues.len(), 1, "{source}: {issues:?}");
        assert!(issues[0].contains(problem), "{source}: {issues:?}");
    }
}
