//! Architecture guard confining parallel-JIT cons field loads to the two
//! `ConsReadOrder`-dispatched chokepoints (`emit_cons_field_load` in
//! `ssa_compiler.rs` and `emit_cdr_load` in `loop_compiler.rs`).
//!
//! In owner-thread parallel execution, cons cells live on the shared heap where
//! concurrent mutators/GC update `car`/`cdr` atomically. A plain Cranelift
//! `.load(...)` is sound only under `ConsReadOrder::MainPlain`; owner-thread
//! code must emit `atomic_load` under `ConsReadOrder::OwnerAtomic` (and
//! `ssa_compiler.rs` must also set `self.emitted_cons_reads = true`).
//!
//! Any future `car`/`cdr`/list-walk codegen under `jit/parallel/` that touches
//! `ConsCell`, `CONS_CAR_OFFSET`, or `CONS_CDR_OFFSET` outside those two
//! audited helpers fails this guard instead of silently emitting a racing plain
//! load on weak memory models.

use std::collections::BTreeSet;
use std::path::Path;

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const PARALLEL_JIT_DIR_FRAGMENT: &str = "emacs_core/runtime/jit/parallel/";

/// Production files under `jit/parallel/` allowed to name `ConsCell`,
/// `CONS_CAR_OFFSET`, or `CONS_CDR_OFFSET`.
const ALLOWED_CONS_OFFSET_FILES: &[&str] = &[
    "emacs_core/runtime/jit/parallel/ssa_compiler.rs",
    "emacs_core/runtime/jit/parallel/loop_compiler.rs",
];

/// Within `ssa_compiler.rs`, only `emit_car_cdr` / `emit_cons_field_load` (and
/// the two op-dispatch callers that pass `CONS_CAR_OFFSET`/`CONS_CDR_OFFSET`
/// into `emit_car_cdr`) may mention cons offsets.
const ALLOWED_SSA_FNS: &[&str] = &[
    "emit_car_cdr",
    "emit_cons_field_load",
    "emit_opaque_op",
    "emit_inst",
];

/// Within `loop_compiler.rs`, only `emit_uncounted_cons_listlen` (via its
/// `ConsReadOrder`-dispatched `emit_cdr_load` closure) may reference
/// `CONS_CDR_OFFSET`.
const ALLOWED_LOOP_FNS: &[&str] = &["emit_uncounted_cons_listlen"];

struct ConsOffsetVisitor {
    current_fn: Option<String>,
    fn_references: BTreeSet<(String, String)>,
    top_level_const_only: bool,
    emitted_cons_reads_set_in_helper: bool,
    ssa_helper_has_atomic_load: bool,
    ssa_helper_matches_cons_read_order: bool,
    loop_fn_has_atomic_load: bool,
    loop_fn_matches_cons_read_order: bool,
}

impl ConsOffsetVisitor {
    fn new() -> Self {
        Self {
            current_fn: None,
            fn_references: BTreeSet::new(),
            top_level_const_only: true,
            emitted_cons_reads_set_in_helper: false,
            ssa_helper_has_atomic_load: false,
            ssa_helper_matches_cons_read_order: false,
            loop_fn_has_atomic_load: false,
            loop_fn_matches_cons_read_order: false,
        }
    }

    fn record_ident(&mut self, ident: &str) {
        if matches!(ident, "CONS_CAR_OFFSET" | "CONS_CDR_OFFSET" | "ConsCell") {
            if let Some(fn_name) = &self.current_fn {
                self.fn_references
                    .insert((fn_name.clone(), ident.to_string()));
            }
        }
        if ident == "OwnerAtomic" {
            match self.current_fn.as_deref() {
                Some("emit_cons_field_load") => self.ssa_helper_matches_cons_read_order = true,
                Some("emit_uncounted_cons_listlen") => {
                    self.loop_fn_matches_cons_read_order = true;
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for ConsOffsetVisitor {
    fn visit_item_mod(&mut self, i: &'ast syn::ItemMod) {
        if i.attrs.iter().any(|a| {
            a.path().is_ident("cfg")
                && a.meta
                    .require_list()
                    .ok()
                    .is_some_and(|l| l.tokens.to_string().contains("test"))
        }) {
            return;
        }
        visit::visit_item_mod(self, i);
    }

    fn visit_item_fn(&mut self, i: &'ast syn::ItemFn) {
        if i.attrs.iter().any(|a| a.path().is_ident("test")) {
            return;
        }
        let prev = self.current_fn.replace(i.sig.ident.to_string());
        visit::visit_item_fn(self, i);
        self.current_fn = prev;
    }

    fn visit_impl_item_fn(&mut self, i: &'ast syn::ImplItemFn) {
        if i.attrs.iter().any(|a| a.path().is_ident("test")) {
            return;
        }
        let prev = self.current_fn.replace(i.sig.ident.to_string());
        visit::visit_impl_item_fn(self, i);
        self.current_fn = prev;
    }

    fn visit_ident(&mut self, i: &'ast syn::Ident) {
        self.record_ident(&i.to_string());
    }

    fn visit_expr_method_call(&mut self, i: &'ast syn::ExprMethodCall) {
        if i.method == "atomic_load" {
            match self.current_fn.as_deref() {
                Some("emit_cons_field_load") => self.ssa_helper_has_atomic_load = true,
                Some("emit_uncounted_cons_listlen") => self.loop_fn_has_atomic_load = true,
                _ => {}
            }
        }
        visit::visit_expr_method_call(self, i);
    }

    fn visit_expr_assign(&mut self, i: &'ast syn::ExprAssign) {
        if self.current_fn.as_deref() == Some("emit_cons_field_load") {
            let lhs_matches = matches!(
                i.left.as_ref(),
                syn::Expr::Field(f)
                    if matches!(&f.member, syn::Member::Named(id) if id == "emitted_cons_reads")
            );
            let rhs_matches = matches!(
                i.right.as_ref(),
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Bool(b),
                    ..
                }) if b.value
            );
            if lhs_matches && rhs_matches {
                self.emitted_cons_reads_set_in_helper = true;
            }
        }
        visit::visit_expr_assign(self, i);
    }

    fn visit_item_const(&mut self, i: &'ast syn::ItemConst) {
        let name = i.ident.to_string();
        if !matches!(name.as_str(), "CONS_CAR_OFFSET" | "CONS_CDR_OFFSET") {
            // Non-cons const referencing ConsCell outside the two offset consts
            // would bypass the chokepoint.
            let prev = self.current_fn.replace(format!("const {name}"));
            visit::visit_item_const(self, i);
            self.current_fn = prev;
            if self
                .fn_references
                .iter()
                .any(|(f, _)| f == &format!("const {name}"))
            {
                self.top_level_const_only = false;
            }
            return;
        }
        visit::visit_item_const(self, i);
    }
}

fn check_parallel_jit_source(rel: &str, src: &str) -> Vec<String> {
    let file = syn::parse_file(src).unwrap_or_else(|e| panic!("failed to parse {rel}: {e}"));
    let mut visitor = ConsOffsetVisitor::new();
    visitor.visit_file(&file);

    let mut violations = Vec::new();
    let is_allowed_file = ALLOWED_CONS_OFFSET_FILES.iter().any(|a| rel.ends_with(a));

    if !is_allowed_file {
        for (fn_name, ident) in &visitor.fn_references {
            violations.push(format!(
                "{rel}: `{fn_name}` references `{ident}` outside the audited \
                 ConsReadOrder chokepoints (ssa_compiler::emit_cons_field_load, \
                 loop_compiler::emit_uncounted_cons_listlen)"
            ));
        }
        // Also catch file-level `use ... ConsCell` or `offset_of!(ConsCell, ...)`
        if src.contains("CONS_CAR_OFFSET")
            || src.contains("CONS_CDR_OFFSET")
            || src.contains("ConsCell")
        {
            violations.push(format!(
                "{rel}: mentions ConsCell / CONS_CAR_OFFSET / CONS_CDR_OFFSET \
                 outside the two audited jit/parallel chokepoint files"
            ));
        }
        return violations;
    }

    if !visitor.top_level_const_only {
        violations.push(format!(
            "{rel}: non-canonical const references ConsCell or cons offsets"
        ));
    }

    if rel.ends_with("ssa_compiler.rs") {
        for (fn_name, ident) in &visitor.fn_references {
            if !ALLOWED_SSA_FNS.contains(&fn_name.as_str()) {
                violations.push(format!(
                    "{rel}: `{fn_name}` references `{ident}` directly; route all \
                     cons field reads through `emit_car_cdr` / `emit_cons_field_load`"
                ));
            }
        }
        if !visitor.ssa_helper_matches_cons_read_order || !visitor.ssa_helper_has_atomic_load {
            violations.push(format!(
                "{rel}: `emit_cons_field_load` must dispatch on `ConsReadOrder::OwnerAtomic` \
                 with `atomic_load`"
            ));
        }
        if !visitor.emitted_cons_reads_set_in_helper {
            violations.push(format!(
                "{rel}: `emit_cons_field_load` must set `self.emitted_cons_reads = true`"
            ));
        }
    } else if rel.ends_with("loop_compiler.rs") {
        for (fn_name, ident) in &visitor.fn_references {
            if !ALLOWED_LOOP_FNS.contains(&fn_name.as_str()) {
                violations.push(format!(
                    "{rel}: `{fn_name}` references `{ident}` directly; route all \
                     cons field reads through `emit_uncounted_cons_listlen` / `emit_cdr_load`"
                ));
            }
        }
        if !visitor.loop_fn_matches_cons_read_order || !visitor.loop_fn_has_atomic_load {
            violations.push(format!(
                "{rel}: `emit_uncounted_cons_listlen` must dispatch on \
                 `ConsReadOrder::OwnerAtomic` with `atomic_load`"
            ));
        }
    }

    violations
}

#[test]
fn architecture_parallel_jit_cons_field_loads_confined_to_cons_read_order_chokepoints() {
    let mut violations = Vec::new();
    let mut audited_files = 0usize;

    for file in production_source_files() {
        if !file.relative.contains(PARALLEL_JIT_DIR_FRAGMENT) {
            continue;
        }
        audited_files += 1;
        let src = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", file.path.display()));
        violations.extend(check_parallel_jit_source(&file.workspace_relative(), &src));
    }

    assert!(
        audited_files >= 2,
        "expected at least ssa_compiler.rs and loop_compiler.rs under {PARALLEL_JIT_DIR_FRAGMENT}"
    );
    assert!(
        violations.is_empty(),
        "parallel JIT cons-field load invariant violated:\n{}",
        violations.join("\n")
    );
}

#[test]
fn architecture_parallel_jit_cons_field_load_guard_catches_synthetic_bypass() {
    let unguarded_new_file = r#"
        fn emit_fast_cadr(b: &mut FunctionBuilder<'_>, p: ClifValue) -> ClifValue {
            b.ins().load(types::I64, MemFlagsData::trusted(), p, CONS_CDR_OFFSET)
        }
    "#;
    let v1 = check_parallel_jit_source(
        "crates/neovm-eval/src/emacs_core/runtime/jit/parallel/new_inline.rs",
        unguarded_new_file,
    );
    assert!(
        !v1.is_empty(),
        "guard must reject cons offset load in a new jit/parallel file"
    );

    let unguarded_ssa_fn = r#"
        impl ParallelSsaCompiler {
            fn emit_cons_field_load(&mut self, v: ClifValue) -> ClifValue {
                let _ = ConsReadOrder::OwnerAtomic;
                self.emitted_cons_reads = true;
                self.fb.ins().atomic_load(types::I64, MemFlagsData::trusted(), v)
            }
            fn emit_rogue_memq(&mut self, v: ClifValue) -> ClifValue {
                self.fb.ins().load(types::I64, MemFlagsData::trusted(), v, CONS_CAR_OFFSET)
            }
        }
    "#;
    let v2 = check_parallel_jit_source(
        "crates/neovm-eval/src/emacs_core/runtime/jit/parallel/ssa_compiler.rs",
        unguarded_ssa_fn,
    );
    assert!(
        v2.iter().any(|m| m.contains("emit_rogue_memq")),
        "guard must reject direct CONS_CAR_OFFSET load outside emit_cons_field_load: {v2:?}"
    );
    let _ = Path::new(PARALLEL_JIT_DIR_FRAGMENT);
}
