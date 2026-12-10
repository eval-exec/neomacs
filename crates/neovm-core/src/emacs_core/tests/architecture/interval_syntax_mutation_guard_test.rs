//! Buffer property writes account for their own syntax delta. Cache keys
//! also need the revision of live plists copied outside that write's bounds.
//! GNU returns the live plist in `textprop.c:590`, copies only the written
//! interval after the split in `textprop.c:1227–1228` and `1279–1280`, and
//! reads the current interval in `syntax.c:389`.

use syn::visit::Visit;

use super::architecture_production_source_roots::production_source_files;

const TRACKED: &[&str] = &[
    "mutate_with_syntax_delta",
    "native_syntax_prop_tick",
    "note_prop_change",
];

#[derive(Default)]
struct Calls {
    functions: Vec<syn::Ident>,
    sites: Vec<(String, String)>,
}

impl Calls {
    fn record(&mut self, called: &syn::Ident) {
        let called = called.to_string();
        if TRACKED.contains(&called.as_str()) {
            let owner = self
                .functions
                .last()
                .map_or_else(|| "<outside function>".to_owned(), ToString::to_string);
            self.sites.push((owner, called));
        }
    }
}

impl<'ast> Visit<'ast> for Calls {
    fn visit_impl_item_fn(&mut self, function: &'ast syn::ImplItemFn) {
        if function.sig.ident == "native_syntax_prop_tick" {
            assert!(matches!(function.vis, syn::Visibility::Inherited));
        }
        self.functions.push(function.sig.ident.clone());
        syn::visit::visit_impl_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        self.functions.push(function.sig.ident.clone());
        syn::visit::visit_item_fn(self, function);
        self.functions.pop();
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.record(&call.method);
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, expression: &'ast syn::ExprPath) {
        if let Some(segment) = expression.path.segments.last() {
            self.record(&segment.ident);
        }
        syn::visit::visit_expr_path(self, expression);
    }
}

#[test]
fn only_buffer_text_can_credit_a_native_syntax_mutation() {
    let mut actual = Vec::new();
    for file in production_source_files() {
        if file.is_test_path() {
            continue;
        }
        let path = file.workspace_relative();
        let source = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|error| panic!("read {path}: {error}"));
        if !TRACKED.iter().any(|name| source.contains(*name)) {
            continue;
        }
        let parsed =
            syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {path}: {error}"));
        let mut calls = Calls::default();
        calls.visit_file(&parsed);
        actual.extend(
            calls
                .sites
                .into_iter()
                .map(|(owner, called)| (path.clone(), owner, called)),
        );
    }

    let value = "neovm-value/src/value/text_props.rs";
    let buffer = "neovm-edit/src/buffer/buffer_text.rs";
    let notes = "neovm-edit/src/buffer/syntax_cache.rs";
    let mut expected = [
        (value, "syntax_prop_tick", "native_syntax_prop_tick"),
        (value, "mutate_with_syntax_delta", "native_syntax_prop_tick"),
        (value, "mutate_with_syntax_delta", "native_syntax_prop_tick"),
        (buffer, "mutate_text_props", "mutate_with_syntax_delta"),
        (buffer, "mutate_text_props", "note_prop_change"),
        (notes, "note_prop_change", "note_prop_change"),
    ]
    .map(|(path, owner, called)| (path.to_owned(), owner.to_owned(), called.to_owned()));
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected);
}
