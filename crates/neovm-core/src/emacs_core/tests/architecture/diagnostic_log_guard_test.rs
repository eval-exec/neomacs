//! Log and trace macros must not call the Lisp printer.
//!
//! `print_value` follows GNU `prin1`: with `print-circle` nil a shared vector
//! DAG expands as a tree. An anonymous command that captures that DAG therefore
//! hangs the GUI when a tracing subscriber records the binding at INFO or
//! DEBUG. Logs go through `diagnostic_repr`, which is bounded and does not
//! call Lisp. This scan rejects the printer idents inside tracing and log
//! macro arguments in production code.

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const LOG_CRATES: &[&str] = &["tracing", "log"];
const LOG_MACROS: &[&str] = &[
    "trace", "debug", "info", "warn", "error", "event", "log", "span",
];

fn is_log_macro_name(name: &str) -> bool {
    LOG_MACROS.contains(&name) || name.ends_with("_span")
}

fn path_segments(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect()
}

fn is_log_path(path: &syn::Path) -> bool {
    let segments = path_segments(path);
    let Some(last) = segments.last() else {
        return false;
    };
    let from_log_crate = segments
        .iter()
        .any(|segment| LOG_CRATES.contains(&segment.as_str()));
    if from_log_crate {
        return is_log_macro_name(last) || last == "instrument";
    }
    // `use tracing::debug; debug!(...)` has no crate segment. A single-segment
    // logging name is still a log macro. `debug_assert!` does not match.
    segments.len() == 1 && is_log_macro_name(last)
}

fn is_forbidden_printer(name: &str) -> bool {
    name == "print_value"
        || name.starts_with("print_value_")
        || name == "prin1"
        || name == "prin1_to_string"
}

fn forbidden_printers(tokens: TokenStream, found: &mut Vec<(String, usize)>) {
    for tree in tokens {
        match tree {
            TokenTree::Ident(ident) => {
                let name = ident.to_string();
                if is_forbidden_printer(&name) {
                    found.push((name, ident.span().start().line));
                }
            }
            TokenTree::Group(group) => forbidden_printers(group.stream(), found),
            _ => {}
        }
    }
}

fn cfg_is_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) => {
            list.path.is_ident("all")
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

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        syn::Item::ExternCrate(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::ForeignMod(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Macro(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::TraitAlias(item) => &item.attrs,
        syn::Item::Type(item) => &item.attrs,
        syn::Item::Union(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

fn impl_item_attrs(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(item) => &item.attrs,
        syn::ImplItem::Fn(item) => &item.attrs,
        syn::ImplItem::Type(item) => &item.attrs,
        syn::ImplItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

fn trait_item_attrs(item: &syn::TraitItem) -> &[syn::Attribute] {
    match item {
        syn::TraitItem::Const(item) => &item.attrs,
        syn::TraitItem::Fn(item) => &item.attrs,
        syn::TraitItem::Type(item) => &item.attrs,
        syn::TraitItem::Macro(item) => &item.attrs,
        _ => &[],
    }
}

struct LogPrinterScan<'a> {
    relative: &'a str,
    violations: Vec<String>,
}

impl LogPrinterScan<'_> {
    fn note(&mut self, tokens: TokenStream, path: &syn::Path) {
        let mut found = Vec::new();
        forbidden_printers(tokens, &mut found);
        for (name, line) in found {
            self.violations.push(format!(
                "{}:{line}: `{name}` inside `{}` — log with diagnostic_repr",
                self.relative,
                path_segments(path).join("::")
            ));
        }
    }
}

impl<'ast> Visit<'ast> for LogPrinterScan<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if !test_only(item_attrs(item)) {
            visit::visit_item(self, item);
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if !test_only(impl_item_attrs(item)) {
            visit::visit_impl_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if !test_only(trait_item_attrs(item)) {
            visit::visit_trait_item(self, item);
        }
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if is_log_path(&mac.path) {
            self.note(mac.tokens.clone(), &mac.path);
        }
        visit::visit_macro(self, mac);
    }

    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        if is_log_path(attr.path())
            && let syn::Meta::List(list) = &attr.meta
        {
            self.note(list.tokens.clone(), attr.path());
        }
        visit::visit_attribute(self, attr);
    }
}

fn scan_source(relative: &str, source: &str) -> Vec<String> {
    let parsed =
        syn::parse_file(source).unwrap_or_else(|error| panic!("parse {relative}: {error}"));
    let mut scan = LogPrinterScan {
        relative,
        violations: Vec::new(),
    };
    scan.visit_file(&parsed);
    scan.violations
}

#[test]
fn production_tracing_macros_do_not_call_print_value() {
    let files = production_source_files();
    assert!(
        files.len() > 500,
        "the scan found only {} source files; check the production source roots",
        files.len()
    );
    let mut violations = Vec::new();
    for file in files.iter().filter(|file| !file.is_test_path()) {
        let relative = file.workspace_relative();
        let source = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.path.display()));
        violations.extend(scan_source(&relative, &source));
    }
    assert!(
        violations.is_empty(),
        "tracing and log macros must render Lisp values with diagnostic_repr:\n{}",
        violations.join("\n")
    );
}

/// Negative row: the scanner rejects printer calls inside tracing and log
/// macros, and accepts `diagnostic_repr` plus printer calls outside those macros.
#[test]
fn the_scan_rejects_print_value_inside_a_tracing_macro() {
    let source = r#"
        fn demo(value: i32) {
            tracing::debug!("binding={}", print_value(&value));
            log::info!("{}", print_value_with_buffers(&value));
            tracing::warn!(form = %prin1_to_string(&value), "expand");
            #[tracing::instrument(fields(shown = print_value(&value)))]
            fn inner() {}
            let shown = print_value(&value);
            tracing::debug!("safe {}", diagnostic_repr(&value));
            eprintln!("{}", print_value(&value));
            tracing::enabled!(tracing::Level::DEBUG);
        }
    "#;
    let violations = scan_source("fixture.rs", source);
    let text = violations.join("\n");
    assert!(
        text.contains("print_value"),
        "negative fixture must report print_value: {text}"
    );
    assert!(
        text.contains("print_value_with_buffers"),
        "negative fixture must report print_value aliases: {text}"
    );
    assert!(
        text.contains("prin1_to_string"),
        "negative fixture must report prin1_to_string: {text}"
    );
    assert_eq!(
        violations.len(),
        4,
        "printer calls outside a log macro, diagnostic_repr, and tracing::enabled must stay allowed:\n{text}"
    );
}
