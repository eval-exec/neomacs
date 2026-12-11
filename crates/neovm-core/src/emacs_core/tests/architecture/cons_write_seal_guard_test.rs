//! Architecture ratchet for sealed cons-cell mutation (AM2 §8 / AM2-P10).
//!
//! Enforces via `syn` AST inspection over all production Rust sources that:
//! 1. No production file outside `neovm-value/src/tagged/cons_cell/` calls or
//!    defines raw cons-word stores (`store_atomic_private`, `set_plain_private`,
//!    `finish_cons_store_in_store`) or constructs a `ConsCell { .. }` literal.
//! 2. `FreshConsSlot::from_raw`, `ConsCell::init_fresh_release`, and
//!    `ConsCell::init_fresh_plain` appear ONLY in the audited GC allocation
//!    modules.
//! 3. `ReclaimedConsSlot::from_raw` and `ConsCell::link_free_list` appear ONLY
//!    in the audited GC sweep/free-list modules.
//! 4. `BoundConsWriteSink::from_validated` appears ONLY in `tagged/gc/cons_write_sink.rs`
//!    (`TaggedHeap::install_cons_write_sink`).
//! 5. No production JIT file emits a Cranelift `.store(` or `store_word(` with
//!    an offset derived from `ConsCell::CAR_OFFSET`, `ConsCell::CDR_OFFSET`,
//!    `CONS_CAR_OFFSET`, `CONS_CDR_OFFSET`, `TAGGED_CONS_CAR`, or
//!    `TAGGED_CONS_CDR` outside `heap_inline::emit_cons_word_store`, and
//!    `NativeConsStoreAdmission` is constructed ONLY in the audited admission
//!    entry points in `jit/compile/heap_inline.rs`.
//! 6. Raw mutable cons pointers (`*mut ConsCell`, `.cast::<ConsCell>()`, and
//!    `cons_cell_mut`) appear ONLY in `tagged/cons_cell/`, `tagged/gc/`, and the
//!    two pre-install pdump relocation modules (`runtime/pdump/mapped_heap.rs`
//!    and `runtime/pdump/convert.rs`, exempt per Note r3 §2.7 because pdump
//!    relocation mutates mapped words strictly before the heap is installed or
//!    visible to any Lisp mutator or ITU watch).

use std::collections::HashSet;
use std::path::Path;

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const CONS_CELL_DIR_FRAGMENT: &str = "tagged/cons_cell/";
const JIT_HEAP_INLINE_SUFFIX: &str = "jit/compile/heap_inline.rs";

const ALLOWED_FRESH_INIT_FILES: &[&str] = &[
    "tagged/cons_cell/mod.rs",
    "tagged/gc/allocation.rs",
    "tagged/gc/mutator_registration/cons_allocation.rs",
    "tagged/gc/owner_alloc_region.rs",
];

const ALLOWED_FREE_LIST_FILES: &[&str] = &[
    "tagged/cons_cell/mod.rs",
    "tagged/gc/cons_blocks.rs",
    "tagged/gc/cons_allocator.rs",
];

const ALLOWED_BOUND_SINK_FILES: &[&str] =
    &["tagged/cons_cell/sink.rs", "tagged/gc/cons_write_sink.rs"];

/// Production modules allowed to handle raw `*mut ConsCell` / `.cast::<ConsCell>()`.
/// `runtime/pdump/mapped_heap.rs` and `runtime/pdump/convert.rs` are pre-install
/// pdump relocation modules (exempt per Note r3 §2.7).
const ALLOWED_MUT_CONS_PTR_FRAGMENTS: &[&str] = &[
    "tagged/cons_cell/",
    "tagged/gc/",
    "runtime/pdump/mapped_heap.rs",
    "runtime/pdump/convert.rs",
];

const ALLOWED_CONS_CELL_MUT_FILES: &[&str] =
    &["runtime/pdump/mapped_heap.rs", "runtime/pdump/convert.rs"];

const ALLOWED_NATIVE_CONS_ADMISSION_FNS: &[&str] = &[
    "new_untagged",
    "new_tagged",
    "emit_cons_store_barrier",
    "emit_tagged_cons_store_barrier",
    "emit_explicit_cons_hull_admission",
    "emit_inline_cons",
];

const CONS_OFFSET_IDENTS: &[&str] = &[
    "CAR_OFFSET",
    "CDR_OFFSET",
    "CONS_CAR_OFFSET",
    "CONS_CDR_OFFSET",
    "TAGGED_CONS_CAR",
    "TAGGED_CONS_CDR",
];

fn matches_any_suffix(rel: &str, allowed: &[&str]) -> bool {
    allowed.iter().any(|suffix| rel.ends_with(suffix))
}

fn matches_any_fragment(rel: &str, allowed: &[&str]) -> bool {
    allowed.iter().any(|frag| rel.contains(frag))
}

fn type_is_cons_cell(ty: &syn::Type) -> bool {
    if let syn::Type::Path(tp) = ty {
        return tp
            .path
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "ConsCell");
    }
    false
}

struct OffsetMentionFinder<'a> {
    tainted_locals: &'a HashSet<String>,
    found: bool,
}

impl<'ast> Visit<'ast> for OffsetMentionFinder<'_> {
    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        if let Some(last) = node.path.segments.last() {
            let ident = last.ident.to_string();
            if CONS_OFFSET_IDENTS.contains(&ident.as_str()) || self.tainted_locals.contains(&ident)
            {
                self.found = true;
                return;
            }
        }
        visit::visit_expr_path(self, node);
    }
}

fn expr_uses_cons_offset(expr: &syn::Expr, tainted_locals: &HashSet<String>) -> bool {
    let mut finder = OffsetMentionFinder {
        tainted_locals,
        found: false,
    };
    finder.visit_expr(expr);
    finder.found
}

fn collect_pat_idents(pat: &syn::Pat, out: &mut Vec<String>) {
    match pat {
        syn::Pat::Ident(ident) => out.push(ident.ident.to_string()),
        syn::Pat::Tuple(tuple) => {
            for elem in &tuple.elems {
                collect_pat_idents(elem, out);
            }
        }
        syn::Pat::Type(pat_type) => collect_pat_idents(&pat_type.pat, out),
        _ => {}
    }
}

struct ConsSealVisitor<'a> {
    rel: &'a str,
    current_fn: Option<String>,
    tainted_offset_locals: HashSet<String>,
    violations: Vec<String>,
}

fn is_cfg_test_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let mut is_test = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("test") {
                is_test = true;
            }
            Ok(())
        });
        is_test
    })
}

fn is_test_source_path(rel: &str) -> bool {
    rel.contains("/tests/")
        || rel.ends_with("_test.rs")
        || rel.ends_with("/tests.rs")
        || rel.contains("/test_support")
}

impl<'ast> Visit<'ast> for ConsSealVisitor<'_> {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if is_cfg_test_attr(&node.attrs) {
            return;
        }
        visit::visit_item_mod(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if is_cfg_test_attr(&node.attrs) {
            return;
        }
        let prev_fn = self.current_fn.replace(node.sig.ident.to_string());
        let prev_tainted = std::mem::take(&mut self.tainted_offset_locals);
        visit::visit_item_fn(self, node);
        self.current_fn = prev_fn;
        self.tainted_offset_locals = prev_tainted;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        if is_cfg_test_attr(&node.attrs) {
            return;
        }
        let prev_fn = self.current_fn.replace(node.sig.ident.to_string());
        let prev_tainted = std::mem::take(&mut self.tainted_offset_locals);
        visit::visit_impl_item_fn(self, node);
        self.current_fn = prev_fn;
        self.tainted_offset_locals = prev_tainted;
    }

    fn visit_local(&mut self, node: &'ast syn::Local) {
        if let Some(init) = &node.init
            && expr_uses_cons_offset(&init.expr, &self.tainted_offset_locals)
        {
            let mut bound = Vec::new();
            collect_pat_idents(&node.pat, &mut bound);
            self.tainted_offset_locals.extend(bound);
        }
        visit::visit_local(self, node);
    }

    fn visit_expr_struct(&mut self, node: &'ast syn::ExprStruct) {
        if let Some(last) = node.path.segments.last() {
            if last.ident == "ConsCell" && !self.rel.contains(CONS_CELL_DIR_FRAGMENT) {
                self.violations.push(format!(
                    "{}: constructs `ConsCell {{ .. }}` literal outside `tagged/cons_cell/`",
                    self.rel
                ));
            }
            if last.ident == "NativeConsStoreAdmission"
                && !self.rel.ends_with(JIT_HEAP_INLINE_SUFFIX)
            {
                self.violations.push(format!(
                    "{}: constructs `NativeConsStoreAdmission` outside `{JIT_HEAP_INLINE_SUFFIX}`",
                    self.rel
                ));
            }
        }
        visit::visit_expr_struct(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*node.func
            && let Some(last) = path.path.segments.last()
            && last.ident == "store_word"
            && node
                .args
                .iter()
                .any(|arg| expr_uses_cons_offset(arg, &self.tainted_offset_locals))
        {
            self.violations.push(format!(
                "{}: calls `store_word` with a cons-slot offset outside `emit_cons_word_store` (in `{}`)",
                self.rel,
                self.current_fn.as_deref().unwrap_or("<top>")
            ));
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_type_ptr(&mut self, node: &'ast syn::TypePtr) {
        if matches!(node.mutability, syn::PointerMutability::Mut(_))
            && type_is_cons_cell(&node.elem)
            && !matches_any_fragment(self.rel, ALLOWED_MUT_CONS_PTR_FRAGMENTS)
        {
            self.violations.push(format!(
                "{}: uses raw `*mut ConsCell` outside audited GC/cons_cell/pre-install-pdump modules (in `{}`)",
                self.rel,
                self.current_fn.as_deref().unwrap_or("<top>")
            ));
        }
        visit::visit_type_ptr(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let name = node.method.to_string();
        if matches!(name.as_str(), "store_atomic_private" | "set_plain_private")
            && !self.rel.contains(CONS_CELL_DIR_FRAGMENT)
        {
            self.violations.push(format!(
                "{}: calls sealed method `{name}` outside `tagged/cons_cell/`",
                self.rel
            ));
        }
        if name == "cons_cell_mut" && !matches_any_suffix(self.rel, ALLOWED_CONS_CELL_MUT_FILES) {
            self.violations.push(format!(
                "{}: calls pre-install pdump helper `cons_cell_mut` outside `runtime/pdump/{{mapped_heap,convert}}.rs` (in `{}`)",
                self.rel,
                self.current_fn.as_deref().unwrap_or("<top>")
            ));
        }
        if name == "cast"
            && let Some(turbo) = &node.turbofish
            && turbo
                .args
                .iter()
                .any(|arg| matches!(arg, syn::GenericArgument::Type(ty) if type_is_cons_cell(ty)))
            && !matches_any_fragment(self.rel, ALLOWED_MUT_CONS_PTR_FRAGMENTS)
        {
            self.violations.push(format!(
                "{}: calls `.cast::<ConsCell>()` outside audited GC/cons_cell/pre-install-pdump modules (in `{}`)",
                self.rel,
                self.current_fn.as_deref().unwrap_or("<top>")
            ));
        }
        if name == "store"
            && node
                .args
                .iter()
                .any(|arg| expr_uses_cons_offset(arg, &self.tainted_offset_locals))
            && !(self.rel.ends_with(JIT_HEAP_INLINE_SUFFIX)
                && self.current_fn.as_deref() == Some("emit_cons_word_store"))
        {
            self.violations.push(format!(
                "{}: emits raw `.store(...)` with a cons-slot offset outside `emit_cons_word_store` (in `{}`)",
                self.rel,
                self.current_fn.as_deref().unwrap_or("<top>")
            ));
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        let segs: Vec<String> = node
            .path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        let joined = segs.join("::");
        if let Some(last) = segs.last() {
            if last == "finish_cons_store_in_store" {
                self.violations.push(format!(
                    "{}: references removed bypass `{joined}`",
                    self.rel
                ));
            }
            if matches!(last.as_str(), "init_fresh_release" | "init_fresh_plain")
                && !matches_any_suffix(self.rel, ALLOWED_FRESH_INIT_FILES)
            {
                self.violations.push(format!(
                    "{}: references fresh-init capability `{joined}` outside audited GC allocators",
                    self.rel
                ));
            }
            if last == "link_free_list" && !matches_any_suffix(self.rel, ALLOWED_FREE_LIST_FILES) {
                self.violations.push(format!(
                    "{}: references free-list capability `{joined}` outside audited GC sweep modules",
                    self.rel
                ));
            }
            if segs.len() >= 2 {
                let pair = format!("{}::{}", segs[segs.len() - 2], last);
                if pair == "FreshConsSlot::from_raw"
                    && !matches_any_suffix(self.rel, ALLOWED_FRESH_INIT_FILES)
                {
                    self.violations.push(format!(
                        "{}: mints `{pair}` outside audited GC allocators",
                        self.rel
                    ));
                }
                if pair == "ReclaimedConsSlot::from_raw"
                    && !matches_any_suffix(self.rel, ALLOWED_FREE_LIST_FILES)
                {
                    self.violations.push(format!(
                        "{}: mints `{pair}` outside audited GC sweep modules",
                        self.rel
                    ));
                }
                if pair == "BoundConsWriteSink::from_validated"
                    && !matches_any_suffix(self.rel, ALLOWED_BOUND_SINK_FILES)
                {
                    self.violations.push(format!(
                        "{}: mints `{pair}` outside `TaggedHeap::install_cons_write_sink`",
                        self.rel
                    ));
                }
                if matches!(
                    pair.as_str(),
                    "NativeConsStoreAdmission::new_untagged"
                        | "NativeConsStoreAdmission::new_tagged"
                ) && !(self.rel.ends_with(JIT_HEAP_INLINE_SUFFIX)
                    && self
                        .current_fn
                        .as_deref()
                        .is_some_and(|f| ALLOWED_NATIVE_CONS_ADMISSION_FNS.contains(&f)))
                {
                    self.violations.push(format!(
                        "{}: mints `{pair}` outside audited native cons-store barrier/alloc sites (in `{}`)",
                        self.rel,
                        self.current_fn.as_deref().unwrap_or("<top>")
                    ));
                }
            }
        }
        visit::visit_expr_path(self, node);
    }
}

fn check_source(src: &str, rel: &str) -> Vec<String> {
    let Ok(file) = syn::parse_file(src) else {
        return vec![format!("{rel}: failed to parse with syn")];
    };
    let mut visitor = ConsSealVisitor {
        rel,
        current_fn: None,
        tainted_offset_locals: HashSet::new(),
        violations: Vec::new(),
    };
    visitor.visit_file(&file);
    visitor.violations
}

fn check_file(path: &Path, rel: &str) -> Vec<String> {
    let Ok(src) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    check_source(&src, rel)
}

#[test]
fn production_cons_cell_write_seal_holds() {
    let mut violations = Vec::new();
    for file in production_source_files() {
        let rel_str = format!("{}/src/{}", file.crate_dir, file.relative);
        if is_test_source_path(&rel_str) {
            continue;
        }
        violations.extend(check_file(&file.path, &rel_str));
    }
    assert!(
        violations.is_empty(),
        "cons-cell write seal violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn native_cons_store_seal_catches_unadmitted_store() {
    let bad_direct = r#"
        fn rogue_store(fb: &mut FunctionBuilder, ptr: Value, val: Value) {
            fb.ins().store(MemFlagsData::trusted(), val, ptr, ConsCell::CAR_OFFSET as i32);
        }
    "#;
    let v1 = check_source(
        bad_direct,
        "neovm-eval/src/emacs_core/runtime/jit/compile/rogue.rs",
    );
    assert!(!v1.is_empty(), "direct cons-offset .store must be rejected");

    let bad_aliased = r#"
        fn rogue_aliased(fb: &mut FunctionBuilder, ptr: Value, val: Value, is_cdr: bool) {
            let field = if is_cdr { ConsCell::CDR_OFFSET } else { ConsCell::CAR_OFFSET };
            fb.ins().store(MemFlagsData::trusted(), val, ptr, field as i32);
        }
    "#;
    let v2 = check_source(
        bad_aliased,
        "neovm-eval/src/emacs_core/runtime/jit/compile/heap_inline.rs",
    );
    assert!(
        !v2.is_empty(),
        "aliased cons-offset .store outside emit_cons_word_store must be rejected"
    );

    let bad_store_word = r#"
        fn rogue_blv(fb: &mut FunctionBuilder, val: Value, cons: Value) {
            store_word(fb, val, cons, TAGGED_CONS_CDR);
        }
    "#;
    let v3 = check_source(
        bad_store_word,
        "neovm-eval/src/emacs_core/runtime/jit/compile/inline_vars.rs",
    );
    assert!(
        !v3.is_empty(),
        "store_word with TAGGED_CONS_CDR must be rejected"
    );

    let bad_forge = r#"
        fn rogue_mint(cell: ClifValue) -> NativeConsStoreAdmission {
            NativeConsStoreAdmission::new_tagged(cell, true)
        }
    "#;
    let v4 = check_source(
        bad_forge,
        "neovm-eval/src/emacs_core/runtime/jit/compile/heap_inline.rs",
    );
    assert!(
        !v4.is_empty(),
        "minting NativeConsStoreAdmission outside audited sites must be rejected"
    );

    let bad_raw_mut = r#"
        fn rogue_raw_ptr(addr: usize, ptr: *mut u8) {
            let _a = addr as *mut ConsCell;
            let _b = ptr.cast::<ConsCell>();
            let _c = mapped.cons_cell_mut(span);
        }
    "#;
    let v5 = check_source(
        bad_raw_mut,
        "neovm-eval/src/emacs_core/lisp/native/builtins/rogue.rs",
    );
    assert_eq!(
        v5.len(),
        3,
        "un-allowlisted `*mut ConsCell`, `.cast::<ConsCell>()`, and `cons_cell_mut` must all be rejected: {v5:?}"
    );
}
