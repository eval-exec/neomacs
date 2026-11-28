//! Architecture guard: the four native subr TLS tables are cleared only
//! through the one funnel that reinstalls them.
//!
//! `green::carrier_tls::reset_carrier_tls` clears `GLOBAL_SUBR_TABLE`,
//! `INLINE_SUBR_TABLE`, `SUBR_LEAVES` and `STATIC_SUBR_OBJECTS`; the documented
//! contract is that the next owner's `install_native_tables` repopulates them.
//! Job reuse honours it (`green/switch.rs`), and the in-place era/serial resume
//! sites must go through `Context::reset_carrier_tls_for_resume`, which clears
//! and immediately reinstalls from `GreenRuntime::bootstrap`.
//!
//! On 2026-11-27 four in-place resume sites called the primitive directly and
//! never reinstalled, so a byte-compiled subr dispatch after an era open minted
//! a hollow `SubrObj` and signalled `(invalid-function #<subr ...>)` (#871).
//! The fix narrowed the item to `pub(super)`, which closes the door at compile
//! time; this guard keeps it closed if the visibility is ever widened again,
//! and catches a NEW in-green caller that clears without reinstalling.
//!
//! The guard resolves the callee by path, not by name: several unrelated
//! modules own a `reset_carrier_tls` of their own (jit/stat, gcc, regex), and
//! a name scan would either miss the funnel or deny those.
#![deny(unsafe_code)]

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

/// Files that may name the primitive `reset_carrier_tls`, with the number of
/// call expressions each is allowed. Definitions are not calls and are checked
/// separately. Counts are a ratchet: a new call in an allowed file fails.
/// - `carrier_tls.rs` defines it and calls the lower crates' resets inside
///   `reset_step!` macros (macro bodies are not `Expr::Call` and are invisible
///   to this scan, so they are covered by the definition check instead).
/// - `green/mod.rs` holds the funnel.
/// - `green/switch.rs` is the carrier job-reuse prologue, which calls it and
///   then `bootstrap.install_native_tables()`.
const ALLOWED_CALLS: &[(&str, usize)] = &[
    (
        "neovm-eval/src/emacs_core/runtime/eval/green/carrier_tls.rs",
        0,
    ),
    ("neovm-eval/src/emacs_core/runtime/eval/green/mod.rs", 1),
    ("neovm-eval/src/emacs_core/runtime/eval/green/switch.rs", 1),
];

/// The primitive must stay scoped to `eval::green`; widened visibility lets a
/// resume site outside the module clear the tables without the funnel.
const DEFINITION_FILE: &str = "neovm-eval/src/emacs_core/runtime/eval/green/carrier_tls.rs";

#[derive(Default)]
struct ResetScanner {
    /// Calls whose callee is named `reset_carrier_tls`, with the full spelling
    /// and whether the path itself names a `carrier_tls` module.
    calls: Vec<(String, bool)>,
    /// `use` items naming `reset_carrier_tls`, with the full spelling and
    /// whether the path names a `carrier_tls` module.
    imports: Vec<(String, bool)>,
    /// `use ... reset_carrier_tls as <other>` renames, which would hide a call
    /// from path-based resolution.
    renames: Vec<String>,
    /// `fn reset_carrier_tls` definitions found in this file with their
    /// visibility rendered as source text.
    definitions: Vec<String>,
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

/// A `#[cfg(test)]` module or item holds test-only calls (the file itself may
/// be a production file: `carrier_tls.rs` carries its reset unit tests below a
/// `#[cfg(test)] mod tests`). Skipping them keeps the ratchet about production
/// code, matching the other architecture scanners.
fn item_is_test(item: &syn::Item) -> bool {
    let attrs = match item {
        syn::Item::Mod(item) => &item.attrs,
        syn::Item::Fn(item) => &item.attrs,
        syn::Item::Impl(item) => &item.attrs,
        syn::Item::Use(item) => &item.attrs,
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Static(item) => &item.attrs,
        syn::Item::Trait(item) => &item.attrs,
        syn::Item::Struct(item) => &item.attrs,
        syn::Item::Enum(item) => &item.attrs,
        _ => return false,
    };
    attrs.iter().any(|attribute| {
        attribute.path().is_ident("test")
            || (attribute.path().is_ident("cfg")
                && attribute
                    .parse_args::<syn::Meta>()
                    .is_ok_and(|meta| cfg_is_test(&meta)))
    })
}

fn path_is_reset(expr: &syn::Expr) -> Option<(String, bool)> {
    let syn::Expr::Path(path) = expr else {
        return None;
    };
    let last = path.path.segments.last()?;
    if last.ident != "reset_carrier_tls" {
        return None;
    }
    let mut text = String::new();
    for segment in path.path.segments.iter() {
        if !text.is_empty() {
            text.push_str("::");
        }
        text.push_str(&segment.ident.to_string());
    }
    let names_carrier_tls = path
        .path
        .segments
        .iter()
        .any(|segment| segment.ident == "carrier_tls");
    Some((text, names_carrier_tls))
}

fn collect_uses(
    tree: &syn::UseTree,
    prefix: &str,
    imports: &mut Vec<(String, bool)>,
    renames: &mut Vec<String>,
) {
    let join = |prefix: &str, segment: &str| {
        if prefix.is_empty() {
            segment.to_string()
        } else {
            format!("{prefix}::{segment}")
        }
    };
    match tree {
        syn::UseTree::Path(path) => {
            let prefix = join(prefix, &path.ident.to_string());
            collect_uses(&path.tree, &prefix, imports, renames);
        }
        syn::UseTree::Name(name) => {
            if name.ident == "reset_carrier_tls" {
                let spelling = join(prefix, "reset_carrier_tls");
                imports.push((spelling.clone(), spelling.contains("carrier_tls")));
            }
        }
        syn::UseTree::Rename(rename) => {
            if rename.ident == "reset_carrier_tls" {
                let spelling = join(prefix, "reset_carrier_tls");
                imports.push((spelling.clone(), spelling.contains("carrier_tls")));
                renames.push(format!("{spelling} as {}", rename.rename));
            }
        }
        syn::UseTree::Glob(_) => {}
        syn::UseTree::Group(group) => {
            for item in &group.items {
                collect_uses(item, prefix, imports, renames);
            }
        }
    }
}

fn visibility_text(visibility: &syn::Visibility) -> String {
    match visibility {
        syn::Visibility::Inherited => "private".to_string(),
        syn::Visibility::Restricted(restricted) => {
            let path = &restricted.path;
            let mut text = String::from("restricted:");
            for segment in path.segments.iter() {
                text.push_str(&segment.ident.to_string());
            }
            text
        }
        syn::Visibility::Public(_) => "pub".to_string(),
    }
}

impl Visit<'_> for ResetScanner {
    fn visit_item(&mut self, node: &syn::Item) {
        if item_is_test(node) {
            return;
        }
        visit::visit_item(self, node);
    }

    fn visit_expr_call(&mut self, node: &syn::ExprCall) {
        if let Some(call) = path_is_reset(&node.func) {
            self.calls.push(call);
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_item_use(&mut self, node: &syn::ItemUse) {
        collect_uses(&node.tree, "", &mut self.imports, &mut self.renames);
        visit::visit_item_use(self, node);
    }

    fn visit_item_fn(&mut self, node: &syn::ItemFn) {
        if node.sig.ident == "reset_carrier_tls" {
            self.definitions.push(format!(
                "fn reset_carrier_tls is {}",
                visibility_text(&node.vis)
            ));
        }
        visit::visit_item_fn(self, node);
    }
}

fn scan(path: &std::path::Path) -> Result<ResetScanner, String> {
    let source = std::fs::read_to_string(path)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    let file = syn::parse_file(&source)
        .map_err(|error| format!("{} did not parse: {error}", path.display()))?;
    let mut scanner = ResetScanner::default();
    scanner.visit_file(&file);
    Ok(scanner)
}

#[test]
fn the_subr_reset_funnel_is_the_only_production_caller() {
    let mut violations = Vec::new();
    let mut observed = Vec::new();
    for file in production_source_files() {
        if file.is_test_path() {
            continue;
        }
        let spelling = file.workspace_relative();
        let scanned = scan(&file.path).unwrap_or_else(|error| panic!("{error}"));
        if scanned.calls.is_empty()
            && scanned.imports.is_empty()
            && scanned.renames.is_empty()
            && scanned.definitions.is_empty()
        {
            continue;
        }
        let allowed = ALLOWED_CALLS
            .iter()
            .find(|(allowed, _)| *allowed == spelling)
            .map(|(_, count)| *count);
        match allowed {
            Some(limit) => {
                // Inside the sanctioned files every `reset_carrier_tls` call is
                // the funnel primitive or a lower crate's carrier reset invoked
                // from it; only the count is ratcheted.
                observed.push((spelling.clone(), scanned.calls.len(), limit));
                if scanned.calls.len() != limit {
                    violations.push(format!(
                        "{spelling}: {} call(s) to reset_carrier_tls, the ratchet allows {limit}; \
                         clear through Context::reset_carrier_tls_for_resume instead",
                        scanned.calls.len()
                    ));
                }
                if !scanned.renames.is_empty() {
                    violations.push(format!(
                        "{spelling}: aliasing import(s) of reset_carrier_tls ({:?}); an alias hides \
                         the call site from this guard",
                        scanned.renames
                    ));
                }
            }
            None => {
                // Outside `eval::green`, only a path that names a `carrier_tls`
                // module can reach the funnel primitive. Other modules own a
                // `reset_carrier_tls` of their own (jit, stats, regex, gc) and
                // are none of this guard's business.
                for (call, names_carrier_tls) in &scanned.calls {
                    if *names_carrier_tls {
                        violations.push(format!(
                            "{spelling}: call `{call}` to the carrier TLS reset outside the \
                             sanctioned files; the four native subr tables would stay empty \
                             after the clear"
                        ));
                    }
                }
                for (import, names_carrier_tls) in &scanned.imports {
                    if *names_carrier_tls {
                        violations.push(format!(
                            "{spelling}: import `{import}` of the carrier TLS reset outside the \
                             sanctioned files; only eval::green may reach it"
                        ));
                    }
                }
                if !scanned.renames.is_empty() {
                    violations.push(format!(
                        "{spelling}: alias import(s) {:?} of reset_carrier_tls outside the \
                         sanctioned files",
                        scanned.renames
                    ));
                }
            }
        }
    }

    let definition = production_source_files()
        .into_iter()
        .find(|file| file.workspace_relative() == DEFINITION_FILE)
        .unwrap_or_else(|| panic!("{DEFINITION_FILE} is missing from the production roots"));
    let scanned = scan(&definition.path).unwrap_or_else(|error| panic!("{error}"));
    if scanned.definitions != vec!["fn reset_carrier_tls is restricted:super".to_string()] {
        violations.push(format!(
            "{DEFINITION_FILE}: definitions {:?}; reset_carrier_tls must be exactly one \
             `pub(super) fn`, so only eval::green can reach it",
            scanned.definitions
        ));
    }

    assert!(
        violations.is_empty(),
        "the native subr TLS reset must go through Context::reset_carrier_tls_for_resume \
         (it reinstalls the four startup tables after clearing them):\n  {}\nobserved allowlist \
         counts: {observed:?}",
        violations.join("\n  ")
    );
}
