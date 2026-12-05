//! Architecture guard for `RootlessTurnWitness` & `request_turn_rootless`
//! (PARALLEL-IN-HOSTED-r6 §2.2 X1, §7 A6) and deletion of `with_host_hop_roots`.
//!
//! Enforces three structural invariants across all production source files:
//! 1. `request_turn_with_roots(&[])` has strictly ONE production call site:
//!    `ChannelPort::request_turn_rootless` in `parallel_entry/keeper_driver.rs`.
//! 2. `request_turn_rootless(...)` has strictly the 4 proven-rootless
//!    production call sites (A6):
//!    - `live_admission.rs::run_parallel_opt_in_owner` (`BootstrapBeforeContext`),
//!    - `thread_control.rs::with_park_scope_on_frame` (`ParkedInTransportTable`),
//!    - `serial_park.rs::resume_ticket_for_collect` (`ParkedInTransportTable`),
//!    - `serial_park.rs::resume` (`ParkedInTransportTable`).
//! 3. `with_host_hop_roots` has ZERO production call sites (all host hops use
//!    `routed_host_hop<H: EscapeRoots + ?Sized>`).

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const EXPECTED_EMPTY_ROOTS_SITE: (&str, &str) = (
    "emacs_core/runtime/eval/parallel_entry/keeper_driver.rs",
    "request_turn_rootless",
);

const EXPECTED_ROOTLESS_SITES: [(&str, &str); 4] = [
    (
        "emacs_core/runtime/eval/parallel_entry/live_admission.rs",
        "run_parallel_opt_in_owner",
    ),
    (
        "emacs_core/runtime/eval/parallel_entry/serial_park.rs",
        "resume",
    ),
    (
        "emacs_core/runtime/eval/parallel_entry/serial_park.rs",
        "resume_ticket_for_collect",
    ),
    (
        "emacs_core/runtime/eval/parallel_entry/thread_control.rs",
        "with_park_scope_on_frame",
    ),
];

fn cfg_is_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) => {
            (list.path.is_ident("all") || list.path.is_ident("any"))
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

fn is_empty_slice_expr(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Reference(reference) => is_empty_slice_expr(&reference.expr),
        syn::Expr::Array(array) => array.elems.is_empty(),
        _ => false,
    }
}

#[derive(Default)]
struct RootlessScan {
    functions: Vec<String>,
    empty_roots_calls: Vec<(usize, String)>,
    rootless_calls: Vec<(usize, String)>,
    legacy_hop_root_calls: Vec<(usize, String)>,
}

impl RootlessScan {
    fn enclosing(&self) -> String {
        self.functions
            .last()
            .cloned()
            .unwrap_or_else(|| "<top level>".to_owned())
    }
}

impl<'ast> Visit<'ast> for RootlessScan {
    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        if test_only(&function.attrs) {
            return;
        }
        self.functions.push(function.sig.ident.to_string());
        visit::visit_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_impl_item_fn(&mut self, function: &'ast syn::ImplItemFn) {
        if test_only(&function.attrs) {
            return;
        }
        self.functions.push(function.sig.ident.to_string());
        visit::visit_impl_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        if !test_only(&module.attrs) {
            visit::visit_item_mod(self, module);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if !test_only(&item.attrs) {
            visit::visit_item_impl(self, item);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        use syn::spanned::Spanned;
        if call.method == "request_turn_with_roots"
            && call
                .args
                .first()
                .is_some_and(|arg| is_empty_slice_expr(arg))
        {
            self.empty_roots_calls
                .push((call.span().start().line, self.enclosing()));
        } else if call.method == "request_turn_rootless" {
            self.rootless_calls
                .push((call.span().start().line, self.enclosing()));
        } else if call.method == "with_host_hop_roots" {
            self.legacy_hop_root_calls
                .push((call.span().start().line, self.enclosing()));
        }
        visit::visit_expr_method_call(self, call);
    }
}

#[test]
fn rootless_turn_witness_and_routed_host_hop_production_guard() {
    let mut empty_roots_found: Vec<(String, String, usize)> = Vec::new();
    let mut rootless_found: Vec<(String, String, usize)> = Vec::new();
    let mut legacy_hop_found: Vec<(String, String, usize)> = Vec::new();

    for file in production_source_files() {
        if file.relative.split('/').any(|part| part == "tests")
            || file.relative.ends_with("_test.rs")
        {
            continue;
        }
        let rel = format!("{}/src/{}", file.crate_dir, file.relative);
        let path = &file.path;
        let src = std::fs::read_to_string(path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        if !src.contains("request_turn_with_roots")
            && !src.contains("request_turn_rootless")
            && !src.contains("with_host_hop_roots")
        {
            continue;
        }
        let parsed =
            syn::parse_file(&src).unwrap_or_else(|err| panic!("parse {}: {err}", path.display()));
        let mut scan = RootlessScan::default();
        scan.visit_file(&parsed);
        for (line, func) in scan.empty_roots_calls {
            empty_roots_found.push((rel.clone(), func, line));
        }
        for (line, func) in scan.rootless_calls {
            rootless_found.push((rel.clone(), func, line));
        }
        for (line, func) in scan.legacy_hop_root_calls {
            legacy_hop_found.push((rel.clone(), func, line));
        }
    }

    assert_eq!(
        empty_roots_found.len(),
        1,
        "request_turn_with_roots(&[]) must have strictly 1 production call site, found: {empty_roots_found:?}"
    );
    assert!(
        empty_roots_found[0]
            .0
            .ends_with(EXPECTED_EMPTY_ROOTS_SITE.0)
            && empty_roots_found[0].1 == EXPECTED_EMPTY_ROOTS_SITE.1,
        "unexpected request_turn_with_roots(&[]) site: {empty_roots_found:?}"
    );

    let mut actual_rootless: Vec<(String, String)> = rootless_found
        .iter()
        .map(|(rel, func, _)| (rel.clone(), func.clone()))
        .collect();
    actual_rootless.sort();
    assert_eq!(
        actual_rootless.len(),
        EXPECTED_ROOTLESS_SITES.len(),
        "A6: request_turn_rootless must have strictly 4 production call sites, found: {rootless_found:?}"
    );
    for (idx, (expected_suffix, expected_fn)) in EXPECTED_ROOTLESS_SITES.iter().enumerate() {
        let (actual_rel, actual_fn) = &actual_rootless[idx];
        assert!(
            actual_rel.ends_with(expected_suffix) && actual_fn == expected_fn,
            "A6 mismatch at index {idx}: expected (*{expected_suffix}, {expected_fn}), got ({actual_rel}, {actual_fn}) from {rootless_found:?}"
        );
    }

    assert!(
        legacy_hop_found.is_empty(),
        "with_host_hop_roots must have 0 production call sites, found: {legacy_hop_found:?}"
    );
}
