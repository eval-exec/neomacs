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
//! 4. `BoundConsWriteSink::from_validated` appears ONLY in `tagged/gc.rs`
//!    (`TaggedHeap::install_cons_write_sink`).

use std::path::Path;

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const CONS_CELL_DIR_FRAGMENT: &str = "tagged/cons_cell/";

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

const ALLOWED_BOUND_SINK_FILES: &[&str] = &["tagged/cons_cell/sink.rs", "tagged/gc.rs"];

fn matches_any_suffix(rel: &str, allowed: &[&str]) -> bool {
    allowed.iter().any(|suffix| rel.ends_with(suffix))
}

struct ConsSealVisitor<'a> {
    rel: &'a str,
    violations: Vec<String>,
}

impl<'ast> Visit<'ast> for ConsSealVisitor<'_> {
    fn visit_expr_struct(&mut self, node: &'ast syn::ExprStruct) {
        if let Some(last) = node.path.segments.last()
            && last.ident == "ConsCell"
            && !self.rel.contains(CONS_CELL_DIR_FRAGMENT)
        {
            self.violations.push(format!(
                "{}: constructs `ConsCell {{ .. }}` literal outside `tagged/cons_cell/`",
                self.rel
            ));
        }
        visit::visit_expr_struct(self, node);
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
            }
        }
        visit::visit_expr_path(self, node);
    }
}

fn check_file(path: &Path, rel: &str) -> Vec<String> {
    let Ok(src) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(file) = syn::parse_file(&src) else {
        return vec![format!("{rel}: failed to parse with syn")];
    };
    let mut visitor = ConsSealVisitor {
        rel,
        violations: Vec::new(),
    };
    visitor.visit_file(&file);
    visitor.violations
}

#[test]
fn production_cons_cell_write_seal_holds() {
    let mut violations = Vec::new();
    for file in production_source_files() {
        let rel_str = format!("{}/src/{}", file.crate_dir, file.relative);
        violations.extend(check_file(&file.path, &rel_str));
    }
    assert!(
        violations.is_empty(),
        "cons-cell write seal violations:\n{}",
        violations.join("\n")
    );
}
