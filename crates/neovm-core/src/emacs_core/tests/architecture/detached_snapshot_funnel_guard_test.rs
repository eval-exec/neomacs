//! Architecture guard for the detached-owner snapshot funnel (lead #18524).
//!
//! A detached parallel owner may read World variables only through the
//! `DetachedSnapshot` its last detach minted. Every collect or park detach
//! of a serial owner therefore goes through one function,
//! `TurnHostOps::detach_owner_for_collect` (`parallel_entry/serial_detach.rs`).
//! It calls `Context::detach_serial_owner_for_collect`, which mints the
//! snapshot, and returns that snapshot to the caller. A second production
//! caller of `detach_serial_owner_for_collect` would be a detach path that
//! drops the snapshot, so this guard admits exactly the one site (the shared
//! body `detach_owner_for_collect_inner`).
//!
//! ALLOCATION A1: a parallel owner-local section must also close its
//! allocation book before it publishes, so `owner_local.rs` may detach only
//! through `detach_owner_for_collect_closed` (which takes the closed-book
//! proof) and may not walk the Context's roots itself
//! (`trace_private_roots`): its only root walk is `OwnerRoots::new`, which
//! takes the proof.

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const FUNNELED: &str = "detach_serial_owner_for_collect";
const FUNNEL_SITE: (&str, &str) = (
    "emacs_core/runtime/eval/parallel_entry/serial_detach.rs",
    "detach_owner_for_collect_inner",
);
/// The owner-local section and the ports its VMs publish through. Since A1
/// r2 every publication sink there takes a `RegionClosed`, so a bypass is a
/// compile error; this scan is the second line.
const OWNER_LOCAL: [&str; 2] = [
    "emacs_core/runtime/eval/parallel_entry/owner_local.rs",
    "emacs_core/runtime/eval/parallel_exec/owner_ports.rs",
];
/// Calls those files may not make (ALLOCATION A1).
const OWNER_LOCAL_FORBIDDEN: [&str; 2] = ["detach_owner_for_collect", "trace_private_roots"];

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
    /// The function or method name whose calls are collected.
    target: &'static str,
    functions: Vec<String>,
    /// `(line, enclosing fn)` of every call of `target`.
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
        if call.method == self.target {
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
                .is_some_and(|segment| segment.ident == self.target)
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

fn scan_source_for(source: &str, target: &'static str) -> FunnelScan {
    let syntax = syn::parse_file(source).expect("parse source file");
    let mut scan = FunnelScan {
        target,
        ..FunnelScan::default()
    };
    if test_only(&syntax.attrs) {
        return scan;
    }
    scan.visit_file(&syntax);
    scan
}

fn scan_source(source: &str) -> FunnelScan {
    scan_source_for(source, FUNNELED)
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
        "a serial-owner collect detach bypasses `detach_owner_for_collect_inner` and drops \
         the owner's DetachedSnapshot: {others:?}"
    );
    assert_eq!(
        funnel.len(),
        1,
        "`detach_owner_for_collect_inner` must call `{FUNNELED}` exactly once: {funnel:?}"
    );
}

#[test]
fn an_owner_local_section_publishes_only_through_the_closed_book() {
    let files = production_source_files();
    let mut found = Vec::new();
    for relative in OWNER_LOCAL {
        let file = files
            .iter()
            .find(|file| file.relative == relative)
            .unwrap_or_else(|| panic!("{relative} is a production source file"));
        let source = std::fs::read_to_string(&file.path).expect("read an owner-local source");
        for target in OWNER_LOCAL_FORBIDDEN {
            for (line, enclosing) in scan_source_for(&source, target).calls {
                found.push((relative, target, line, enclosing));
            }
        }
    }
    assert!(
        found.is_empty(),
        "an owner-local source publishes without closing its allocation book: \
         use `detach_owner_for_collect_closed` and `OwnerRoots::new`: {found:?}"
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

#[test]
fn the_owner_local_scan_sees_an_unclosed_publication() {
    let planted = r#"
        impl Section {
            fn give_back(&mut self, ev: &mut Context) {
                let _ = state.ops.detach_owner_for_collect(ev, epoch);
                let _ = state.ops.detach_owner_for_collect_closed(ev, epoch, &closed);
            }
            fn roots(ctx: &Context) {
                ctx.trace_private_roots(&mut values);
            }
        }
    "#;
    let detach: Vec<_> = scan_source_for(planted, "detach_owner_for_collect")
        .calls
        .into_iter()
        .map(|(_, f)| f)
        .collect();
    assert_eq!(detach, ["give_back"], "the closed variant is not a match");
    let walk: Vec<_> = scan_source_for(planted, "trace_private_roots")
        .calls
        .into_iter()
        .map(|(_, f)| f)
        .collect();
    assert_eq!(walk, ["roots"]);
}
