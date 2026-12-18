//! Architecture guard: no unbounded Lisp `print_value*` calls inside tracing macros.
//!
//! Neomacs's Lisp printer (`print_value`, `print_value_with_eval`, ...) preserves
//! GNU Emacs 31.1's observable semantics, including exponential expansion of shared
//! acyclic DAGs when `print-circle` is `nil` and full traversal of closures and
//! strings. Invoking it from a `tracing::*!` call site causes unbounded CPU and RSS
//! growth whenever INFO/DEBUG logging is enabled (issue #975).
//!
//! This guard parses every production Rust source file and inspects the token trees
//! of every `tracing::{trace, debug, info, warn, error, event}!` invocation outside
//! `#[cfg(test)]` / `#[test]` items. Comments and string literals are ignored by
//! tokenization. Any identifier referencing an unbounded printer function fails the
//! build; use `crate::emacs_core::print::diagnostic_value` / `diagnostic_values` /
//! `format_value_for_diagnostic` instead.

use std::path::{Path, PathBuf};

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const TRACING_MACROS: &[&str] = &["trace", "debug", "info", "warn", "error", "event"];

const UNBOUNDED_PRINTER_IDENTS: &[&str] = &[
    "print_value",
    "print_value_with_options",
    "print_value_with_buffers",
    "print_value_with_eval",
    "print_value_in_state",
    "print_value_in_state_with_options",
    "print_value_bytes",
    "print_value_bytes_with_eval",
    "print_value_bytes_in_state",
    "print_value_bytes_in_state_with_options",
];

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

fn is_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("test")
            || (attr.path().is_ident("cfg")
                && attr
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

fn is_tracing_macro(path: &syn::Path) -> bool {
    let segments: Vec<String> = path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    match segments.as_slice() {
        [prefix, name] if prefix == "tracing" => TRACING_MACROS.contains(&name.as_str()),
        [name] => TRACING_MACROS.contains(&name.as_str()),
        _ => false,
    }
}

fn collect_unbounded_printer_idents(tokens: TokenStream, found: &mut Vec<(String, usize)>) {
    for tree in tokens {
        match tree {
            TokenTree::Group(group) => collect_unbounded_printer_idents(group.stream(), found),
            TokenTree::Ident(ident) => {
                let name = ident.to_string();
                if UNBOUNDED_PRINTER_IDENTS.contains(&name.as_str()) {
                    found.push((name, ident.span().start().line));
                }
            }
            _ => {}
        }
    }
}

struct TracingPrinterScan<'a> {
    relative: &'a str,
    violations: Vec<String>,
}

impl<'ast> Visit<'ast> for TracingPrinterScan<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if is_test_only(item_attrs(item)) {
            return;
        }
        visit::visit_item(self, item);
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if is_test_only(&item.attrs) {
            return;
        }
        visit::visit_impl_item_fn(self, item);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if is_tracing_macro(&mac.path) {
            let mut found = Vec::new();
            collect_unbounded_printer_idents(mac.tokens.clone(), &mut found);
            for (name, line) in found {
                self.violations.push(format!(
                    "{}:{line}: unbounded `{name}` inside tracing macro; use `diagnostic_value` / `diagnostic_values` / `format_value_for_diagnostic`",
                    self.relative
                ));
            }
        }
        visit::visit_macro(self, mac);
    }
}

fn collect_rs_files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "tests") {
                continue;
            }
            collect_rs_files_under(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !file_name.ends_with("_test.rs") && !file_name.starts_with("test_") {
                out.push(path);
            }
        }
    }
}

#[test]
fn tracing_macros_never_call_unbounded_print_value() {
    let mut files: Vec<(String, PathBuf)> = production_source_files()
        .into_iter()
        .filter(|file| !file.is_test_path())
        .map(|file| (file.workspace_relative(), file.path))
        .collect();

    // Also include the binary crate `crates/neomacs/src` so GUI/CLI tracing
    // call sites obey the same invariant.
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let neomacs_src = workspace_root.join("crates/neomacs/src");
    let mut extra = Vec::new();
    collect_rs_files_under(&neomacs_src, &mut extra);
    for path in extra {
        let rel = path
            .strip_prefix(workspace_root.join("crates"))
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        files.push((rel, path));
    }

    assert!(
        files.len() > 500,
        "the scan found only {} source files; check the production source roots",
        files.len()
    );

    let mut violations = Vec::new();
    for (relative, path) in &files {
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let parsed =
            syn::parse_file(&source).unwrap_or_else(|error| panic!("parse {relative}: {error}"));
        let mut scan = TracingPrinterScan {
            relative,
            violations: Vec::new(),
        };
        scan.visit_file(&parsed);
        violations.extend(scan.violations);
    }

    assert!(
        violations.is_empty(),
        "replace unbounded printer calls inside tracing macros with bounded diagnostic helpers:\n{}",
        violations.join("\n")
    );
}

#[test]
fn the_scan_flags_unbounded_print_value_inside_tracing_macros_only() {
    let source = r#"
        fn production(ctx: &Ctx, val: &Value, vals: &[Value]) {
            tracing::debug!("binding={}", crate::emacs_core::print::print_value(val));
            tracing::info!(
                events = ?vals.iter().map(print_value).collect::<Vec<_>>(),
                "events"
            );
            tracing::warn!(val = %print_value_with_eval(ctx, val), "warn");
            tracing::debug!("print_value is mentioned only in a string literal");
            // tracing::debug!("print_value in a comment");
            tracing::debug!("bounded={}", diagnostic_value(val));
            tracing::debug!("bounded_slice={}", diagnostic_values(vals));
        }

        #[cfg(test)]
        mod tests {
            fn allowed_in_tests(val: &Value) {
                tracing::debug!("test={}", print_value(val));
            }
        }
    "#;
    let parsed = syn::parse_file(source).expect("fixture parses");
    let mut scan = TracingPrinterScan {
        relative: "fixture.rs",
        violations: Vec::new(),
    };
    scan.visit_file(&parsed);
    assert_eq!(scan.violations.len(), 3, "{:#?}", scan.violations);
    assert!(scan.violations[0].contains("`print_value`"));
    assert!(scan.violations[1].contains("`print_value`"));
    assert!(scan.violations[2].contains("`print_value_with_eval`"));
}
