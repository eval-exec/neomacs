//! Architecture guard for the detached-owner snapshot funnel (lead #18524).
//!
//! A detached parallel owner may read World variables only through the
//! `DetachedSnapshot` its last detach minted. Every collect or park detach
//! of a serial owner therefore goes through one function,
//! `TurnHostOps::detach_owner_for_collect` (`parallel_entry/serial_detach.rs`).
//! It calls `Context::detach_serial_owner_for_collect`, which mints the
//! snapshot, and returns that snapshot to the caller. A second production
//! caller of `detach_serial_owner_for_collect` would be a detach path that
//! drops the snapshot, so this guard admits exactly the one site.

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const FUNNELED: &str = "detach_serial_owner_for_collect";
const FUNNEL_SITE: (&str, &str) = (
    "emacs_core/runtime/eval/parallel_entry/serial_detach.rs",
    "detach_owner_for_collect",
);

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

#[derive(Default)]
struct FunnelScan {
    functions: Vec<String>,
    /// `(line, enclosing fn)` of every call of [`FUNNELED`].
    calls: Vec<(usize, String)>,
}

impl<'ast> Visit<'ast> for FunnelScan {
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
        if call.method == FUNNELED {
            use syn::spanned::Spanned;
            self.calls.push((
                call.span().start().line,
                self.functions
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "<top level>".to_owned()),
            ));
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func
            && path
                .path
                .segments
                .last()
                .is_some_and(|segment| segment.ident == FUNNELED)
        {
            use syn::spanned::Spanned;
            self.calls.push((
                call.span().start().line,
                self.functions
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "<top level>".to_owned()),
            ));
        }
        visit::visit_expr_call(self, call);
    }
}

fn scan_source(source: &str) -> FunnelScan {
    let syntax = syn::parse_file(source).expect("parse source file");
    if test_only(&syntax.attrs) {
        return FunnelScan::default();
    }
    let mut scan = FunnelScan::default();
    scan.visit_file(&syntax);
    scan
}

#[test]
fn every_serial_owner_collect_detach_goes_through_the_snapshot_funnel() {
    let mut sites = Vec::new();
    for file in production_source_files() {
        if file.relative.split('/').any(|part| part == "tests") {
            continue;
        }
        let source = std::fs::read_to_string(&file.path).expect("read source file");
        if !source.contains(FUNNELED) {
            continue;
        }
        for (line, enclosing) in scan_source(&source).calls {
            sites.push((file.relative.clone(), line, enclosing));
        }
    }
    let funnel: Vec<_> = sites
        .iter()
        .filter(|(file, _, enclosing)| (file.as_str(), enclosing.as_str()) == FUNNEL_SITE)
        .collect();
    let others: Vec<_> = sites
        .iter()
        .filter(|(file, _, enclosing)| (file.as_str(), enclosing.as_str()) != FUNNEL_SITE)
        .collect();
    assert!(
        others.is_empty(),
        "a serial-owner collect detach bypasses `detach_owner_for_collect` and drops the \
         owner's DetachedSnapshot: {others:?}"
    );
    assert_eq!(
        funnel.len(),
        1,
        "`detach_owner_for_collect` must call `{FUNNELED}` exactly once: {funnel:?}"
    );
}

#[test]
fn the_funnel_scan_sees_planted_calls_and_skips_test_code() {
    let planted = r#"
        impl Ops {
            fn detach_owner_for_collect(&mut self, ev: &mut Context) {
                self.detach_with(|t| ev.detach_serial_owner_for_collect(epoch, t));
            }
            fn rogue_park(&mut self, ev: &mut Context) {
                let _ = Context::detach_serial_owner_for_collect(ev, epoch, t);
            }
            #[cfg(test)]
            fn a_test_helper(&mut self, ev: &mut Context) {
                let _ = ev.detach_serial_owner_for_collect(epoch, t);
            }
        }
    "#;
    let calls = scan_source(planted).calls;
    let enclosing: Vec<_> = calls.iter().map(|(_, f)| f.as_str()).collect();
    assert_eq!(enclosing, ["detach_owner_for_collect", "rogue_park"]);
}
