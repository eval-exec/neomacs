//! Keep raw interval storage and mutation entry points within their audited
//! owners. The inventory includes feature-gated code that can build with
//! `test` disabled. It counts identifier uses in macro input, without
//! expanding procedural macros or resolving Rust types.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{TokenStream, TokenTree};
use syn::ext::IdentExt;
use syn::visit::{self, Visit};
use syn::{Expr, Ident, Member, Visibility};

use super::architecture_production_source_roots::production_source_files;
use super::architecture_test_support_evidence_cfg_test::expr_attrs;
use super::architecture_transmute_guard_test::{item_attributes, test_only};

const OWNER: &str = "neovm-value/src/value/text_props.rs";
const OPERATIONS: &[&str] = &[
    "intervals_mut",
    "clear_string_intervals",
    "text_props_replace",
    "set_node_plist",
    "publish_interval_plists",
    // Raw interval-plist spines. The name is shared with other GC walks, so
    // every production ident is frozen. A new caller rejects this inventory.
    "for_each_root",
];

const EXPECTED: &[(&str, &str, usize)] = &[
    ("neovm-value/src/heap_types.rs", "intervals_mut", 1),
    ("neovm-value/src/tagged/mutate.rs", "intervals_mut", 1),
    ("neovm-value/src/value/mod.rs", "clear_string_intervals", 2),
    (
        "neovm-value/src/tagged/gc/mutator_registration/symbol_authority/combined_inputs/tests.rs",
        "intervals_mut",
        2,
    ),
    (
        "neovm-edit/src/buffer/buffer_text.rs",
        "text_props_replace",
        1,
    ),
    (
        "neovm-edit/src/buffer/edit_transaction.rs",
        "text_props_replace",
        1,
    ),
    ("neovm-edit/src/buffer/buffer.rs", "text_props_replace", 1),
    (OWNER, "set_node_plist", 3),
    (OWNER, "publish_interval_plists", 3),
    (
        "neovm-display/src/emacs_core/display/xdisp/mod.rs",
        "for_each_root",
        1,
    ),
    (
        "neovm-display/src/emacs_core/display/xdisp/mode_line_gc.rs",
        "for_each_root",
        1,
    ),
    ("neovm-edit/src/buffer/buffer.rs", "for_each_root", 1),
    ("neovm-edit/src/buffer/buffer_text.rs", "for_each_root", 2),
    (
        "neovm-eval/src/emacs_core/lisp/load/mod.rs",
        "for_each_root",
        1,
    ),
    (
        "neovm-eval/src/emacs_core/runtime/eval/keyboard/input_method.rs",
        "for_each_root",
        1,
    ),
    ("neovm-value/src/heap_types.rs", "for_each_root", 2),
    (
        "neovm-value/src/heap_types/threading.rs",
        "for_each_root",
        1,
    ),
    ("neovm-value/src/tagged/gc/census.rs", "for_each_root", 1),
    (
        "neovm-value/src/tagged/gc/concurrent.rs",
        "for_each_root",
        1,
    ),
    ("neovm-value/src/tagged/gc/gc_thread.rs", "for_each_root", 1),
    (
        "neovm-value/src/tagged/gc/incremental.rs",
        "for_each_root",
        2,
    ),
    (
        "neovm-value/src/tagged/gc/mark_sweep.rs",
        "for_each_root",
        5,
    ),
    (
        "neovm-value/src/tagged/gc/publication_roots.rs",
        "for_each_root",
        1,
    ),
    (OWNER, "for_each_root", 2),
];

const PRIVATE_MEMBERS: &[&str] = &[
    "IntervalTree::nodes",
    "IntervalNode::plist",
    "publish_interval_plists",
];

struct Scan<'a> {
    path: &'a str,
    uses: BTreeMap<&'static str, usize>,
    private_members: BTreeMap<&'static str, usize>,
    violations: Vec<String>,
}

impl Scan<'_> {
    fn record_ident(&mut self, ident: &Ident) {
        let ident = ident.unraw();
        if let Some(&operation) = OPERATIONS.iter().find(|&&name| ident == name) {
            *self.uses.entry(operation).or_default() += 1;
        }
        if self.path != OWNER && (ident == "IntervalTree" || ident == "IntervalNode") {
            self.violations.push(format!(
                "{}: raw interval type `{ident}` outside {OWNER}",
                self.path
            ));
        }
    }

    fn record_private_member(&mut self, member: &'static str, visibility: &Visibility) {
        *self.private_members.entry(member).or_default() += 1;
        if self.path != OWNER || !matches!(visibility, Visibility::Inherited) {
            self.violations.push(format!(
                "{}: `{member}` must be private to {OWNER}",
                self.path
            ));
        }
    }

    fn inspect_tokens(&mut self, tokens: TokenStream) {
        for token in tokens {
            match token {
                TokenTree::Group(group) => self.inspect_tokens(group.stream()),
                TokenTree::Ident(ident) => self.record_ident(&ident),
                _ => {}
            }
        }
    }
}

fn member_is(member: &Member, name: &str) -> bool {
    matches!(member, Member::Named(ident) if ident.unraw() == name)
}

fn is_interval_tree(expr: &Expr) -> bool {
    match expr {
        Expr::Field(field) => member_is(&field.member, "intervals"),
        Expr::MethodCall(call) => call.method.unraw() == "intervals",
        Expr::Paren(paren) => is_interval_tree(&paren.expr),
        Expr::Group(group) => is_interval_tree(&group.expr),
        _ => false,
    }
}

fn is_interval_node_lookup(expr: &Expr) -> bool {
    match expr {
        Expr::Field(field) => member_is(&field.member, "nodes") && is_interval_tree(&field.base),
        Expr::Index(index) => is_interval_node_lookup(&index.expr),
        Expr::MethodCall(call) => is_interval_node_lookup(&call.receiver),
        Expr::Paren(paren) => is_interval_node_lookup(&paren.expr),
        Expr::Group(group) => is_interval_node_lookup(&group.expr),
        Expr::Reference(reference) => is_interval_node_lookup(&reference.expr),
        Expr::Unary(unary) => is_interval_node_lookup(&unary.expr),
        _ => false,
    }
}

impl<'ast> Visit<'ast> for Scan<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if !test_only(item_attributes(item)) {
            visit::visit_item(self, item);
        }
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if self.path == OWNER {
            let guarded = match item.ident.to_string().as_str() {
                "IntervalTree" => Some(("nodes", "IntervalTree::nodes")),
                "IntervalNode" => Some(("plist", "IntervalNode::plist")),
                _ => None,
            };
            if let Some((field_name, member)) = guarded {
                for field in &item.fields {
                    if field
                        .ident
                        .as_ref()
                        .is_some_and(|ident| ident == field_name)
                        && !test_only(&field.attrs)
                    {
                        self.record_private_member(member, &field.vis);
                    }
                }
            }
        }
        visit::visit_item_struct(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if item.sig.ident.unraw() == "publish_interval_plists" {
            self.record_private_member("publish_interval_plists", &item.vis);
        }
        visit::visit_item_fn(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if !test_only(&item.attrs) {
            if item.sig.ident.unraw() == "publish_interval_plists" {
                self.record_private_member("publish_interval_plists", &item.vis);
            }
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
        if !test_only(&item.attrs) {
            visit::visit_impl_item_const(self, item);
        }
    }

    fn visit_impl_item_macro(&mut self, item: &'ast syn::ImplItemMacro) {
        if !test_only(&item.attrs) {
            visit::visit_impl_item_macro(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        let attributes = match item {
            syn::TraitItem::Const(item) => &item.attrs[..],
            syn::TraitItem::Fn(item) => &item.attrs[..],
            syn::TraitItem::Macro(item) => &item.attrs[..],
            syn::TraitItem::Type(item) => &item.attrs[..],
            _ => &[],
        };
        if !test_only(attributes) {
            visit::visit_trait_item(self, item);
        }
    }

    fn visit_expr(&mut self, expression: &'ast Expr) {
        if !test_only(expr_attrs(expression)) {
            visit::visit_expr(self, expression);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if !test_only(&local.attrs) {
            visit::visit_local(self, local);
        }
    }

    fn visit_stmt_macro(&mut self, item: &'ast syn::StmtMacro) {
        if !test_only(&item.attrs) {
            visit::visit_stmt_macro(self, item);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.record_ident(&call.method);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_path_segment(&mut self, segment: &'ast syn::PathSegment) {
        self.record_ident(&segment.ident);
        visit::visit_path_segment(self, segment);
    }

    fn visit_use_name(&mut self, name: &'ast syn::UseName) {
        self.record_ident(&name.ident);
    }

    fn visit_use_rename(&mut self, rename: &'ast syn::UseRename) {
        self.record_ident(&rename.ident);
    }

    fn visit_use_path(&mut self, path: &'ast syn::UsePath) {
        self.record_ident(&path.ident);
        visit::visit_use_path(self, path);
    }

    fn visit_token_stream(&mut self, tokens: &'ast TokenStream) {
        self.inspect_tokens(tokens.clone());
    }

    fn visit_expr_field(&mut self, field: &'ast syn::ExprField) {
        if self.path != OWNER {
            let member = if member_is(&field.member, "nodes") && is_interval_tree(&field.base) {
                Some("IntervalTree::nodes")
            } else if member_is(&field.member, "plist") && is_interval_node_lookup(&field.base) {
                Some("IntervalNode::plist")
            } else {
                None
            };
            if let Some(member) = member {
                self.violations.push(format!(
                    "{}: raw `{member}` access outside {OWNER}",
                    self.path
                ));
            }
        }
        visit::visit_expr_field(self, field);
    }
}

fn scan_source<'a>(path: &'a str, source: &str) -> Result<Scan<'a>, String> {
    let mut scan = Scan {
        path,
        uses: BTreeMap::new(),
        private_members: BTreeMap::new(),
        violations: Vec::new(),
    };
    if path == OWNER
        || ["IntervalTree", "IntervalNode", "nodes"]
            .into_iter()
            .chain(OPERATIONS.iter().copied())
            .any(|name| source.contains(name))
    {
        let parsed = syn::parse_file(source).map_err(|error| format!("parse {path}: {error}"))?;
        if !test_only(&parsed.attrs) {
            scan.visit_file(&parsed);
        }
    }
    Ok(scan)
}

type Uses = BTreeMap<(String, &'static str), usize>;

fn audit_inventory(actual: &Uses) -> Vec<String> {
    let expected: Uses = EXPECTED
        .iter()
        .map(|&(path, name, count)| ((path.to_owned(), name), count))
        .collect();
    let sites: BTreeSet<_> = expected.keys().chain(actual.keys()).collect();
    let mut violations = Vec::new();
    for site in sites {
        let observed = actual.get(site).copied().unwrap_or(0);
        let allowed = expected.get(site).copied().unwrap_or(0);
        if observed != allowed {
            let (path, operation) = site;
            violations.push(format!(
                "{path}: `{operation}` has {observed} uses, expected {allowed}"
            ));
        }
    }
    violations
}

#[test]
fn interval_plist_access_stays_at_audited_sites() {
    let mut uses = Uses::new();
    let mut violations = Vec::new();
    let mut owner_found = false;
    for file in production_source_files() {
        if file
            .relative
            .split('/')
            .any(|component| component == "tests")
        {
            continue;
        }
        let path = file.workspace_relative();
        let source = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|error| panic!("read {path}: {error}"));
        let scan = scan_source(&path, &source).unwrap_or_else(|error| panic!("{error}"));
        if path == OWNER {
            owner_found = true;
            for member in PRIVATE_MEMBERS {
                if scan.private_members.get(member) != Some(&1) {
                    violations.push(format!("{OWNER}: expected one declaration of `{member}`"));
                }
            }
        }
        violations.extend(scan.violations);
        uses.extend(
            scan.uses
                .into_iter()
                .map(|(name, count)| ((path.clone(), name), count)),
        );
    }
    assert!(owner_found, "missing interval plist owner {OWNER}");
    violations.extend(audit_inventory(&uses));
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn interval_plist_guard_rejects_a_seeded_raw_write() {
    let path = "neovm-value/src/seeded_interval_plist_writer.rs";
    let scan = scan_source(
        path,
        r#"
        fn leak(table: &mut TextPropertyTable, value: Value) {
            table.intervals.nodes[0].plist = value;
        }
        fn ordinary_overlay_and_gc_access(overlay: &mut Overlay, gc: &Gc) {
            overlay.plist = Value::NIL;
            gc.nodes[0].plist.as_ref();
        }
        #[cfg(all(test, feature = "test-support"))]
        mod tests {
            fn ignored(table: &mut TextPropertyTable, value: Value) {
                table.intervals.nodes[0].plist = value;
            }
        }
    "#,
    )
    .expect("parse the seeded source");
    assert_eq!(
        scan.violations,
        [
            format!("{path}: raw `IntervalNode::plist` access outside {OWNER}"),
            format!("{path}: raw `IntervalTree::nodes` access outside {OWNER}"),
        ]
    );
}

#[test]
fn interval_plist_guard_counts_function_items_and_macro_inputs() {
    let path = "neovm-value/src/seeded_interval_plist_use.rs";
    let scan = scan_source(
        path,
        r#"
        use crate::clear_string_intervals as clear;
        #[cfg(any(test, feature = "test-support"))]
        fn feature_code(string: &mut LispString) {
            string.intervals_mut();
            let writer = LispString::intervals_mut;
            let writer = <LispString>::intervals_mut;
            delegate!(LispString::intervals_mut);
        }
        #[cfg(test)]
        fn test_only(string: &mut LispString) {
            string.intervals_mut();
        }
    "#,
    )
    .expect("parse the seeded source");
    assert_eq!(
        scan.uses,
        BTreeMap::from([("clear_string_intervals", 1), ("intervals_mut", 4)])
    );
    let actual = scan
        .uses
        .into_iter()
        .map(|(name, count)| ((path.to_owned(), name), count))
        .collect();
    let violations = audit_inventory(&actual);
    assert!(violations.contains(&format!("{path}: `intervals_mut` has 4 uses, expected 0")));
    assert!(scan_source(path, "fn broken { value.intervals_mut()").is_err());
}
