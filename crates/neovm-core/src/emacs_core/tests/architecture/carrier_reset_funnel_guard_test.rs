//! Architecture TRIPWIRE (not the fence): the carrier-TLS native subr tables
//! are cleared only through `green::carrier_tls::reset_carrier_tls`, whose
//! return value is the reinstall proof (see `ClearedNativeTables`).
//!
//! # What actually enforces the obligation
//!
//! The fence is the type, not this file: `reset_carrier_tls` returns a
//! `#[must_use] ClearedNativeTables` whose `Drop` panics in debug/test builds
//! when it is dropped unconsumed, `deny(unused_must_use)` makes a bare discard
//! a hard error in every profile, and only
//! `GreenBootstrap::reinstall_native_tables` / `SavedNativeTables::install`
//! consume it. This scan is a cheap STATIC TRIPWIRE for the common
//! direct-call / import / fn-pointer regression, so that it fails at test time
//! in every profile rather than only in a debug build. Do not read it as the
//! fence.
//!
//! # What it cannot catch (fail closed, named rather than skipped)
//!
//! - an `include!`/`#[path]` file the production-source enumerator cannot see
//!   (the same blind spot as #40);
//! - `mem::forget(proof)` — the Drop cannot fire by construction;
//! - an alias of one of the three non-`carrier_tls` clearers
//!   (`use …::value::reset_carrier_tls as x; x();`): the rename row is scoped
//!   to `carrier_tls` so it does not false-positive on the ~40 unrelated
//!   `reset_carrier_tls` functions. Closing it needs the registration seam
//!   recorded in the Design horizon.
#![deny(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::{crates_dir, production_source_files};

/// The proof-returning funnel: the only file that may call an underlying table
/// clearer, define `reset_carrier_tls`, or name it from a macro body.
const FUNNEL_FILE: &str = "neovm-eval/src/emacs_core/runtime/eval/green/carrier_tls.rs";

/// The crate root that must carry the `deny(unused_must_use)` half of the
/// fence; a tripwire row below asserts it is still there.
const CRATE_ROOT_FILE: &str = "neovm-eval/src/lib.rs";

/// Files that may call the funnel, with the exact number of calls each may
/// make. Every entry must be observed, so a moved/renamed file cannot silently
/// drop its ratchet row.
const ALLOWED_CALLS: &[(&str, usize)] = &[
    (FUNNEL_FILE, 0),
    ("neovm-eval/src/emacs_core/runtime/eval/green/mod.rs", 1),
    ("neovm-eval/src/emacs_core/runtime/eval/green/switch.rs", 1),
];

/// Files that may call the proof's `consume()`: the two installers, and the
/// funnel file's two rows (the protocol row and the legal-path row). Only
/// files under `eval/green/` are checked, so unrelated `consume()` methods
/// (e.g. `PollBudget::consume`) are out of scope.
const ALLOWED_CONSUME: &[(&str, usize)] = &[(
    "neovm-eval/src/emacs_core/runtime/eval/green/bootstrap.rs",
    2,
)];

#[derive(Default)]
struct ResetScanner {
    /// Calls whose path names `carrier_tls::reset_carrier_tls`.
    funnel_calls: Vec<String>,
    /// Calls to one of the four underlying table clearers.
    underlying_calls: Vec<String>,
    /// A funnel/clearer reset used as a value (fn pointer), which would launder
    /// a call past the call-site ratchet.
    value_uses: Vec<String>,
    /// `use` items that would make the funnel reachable by a short name: a
    /// `carrier_tls` glob or module alias, or an import naming a
    /// `reset_carrier_tls`. Rendered for the failure message.
    hidden_imports: Vec<String>,
    /// Macro bodies naming `reset_carrier_tls`, which `Expr::Call` cannot see.
    macro_mentions: Vec<String>,
    /// `fn reset_carrier_tls` definitions: `(visibility, return type)`.
    definitions: Vec<(String, String)>,
    /// `.consume()` method calls in this file.
    consume_calls: usize,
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

/// `#[cfg(test)]` / `#[test]` items hold test-only code: the ratchet is about
/// production call sites, and every other architecture scanner skips them too.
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

fn render_path(path: &syn::Path) -> String {
    let mut text = String::new();
    for segment in path.segments.iter() {
        if !text.is_empty() {
            text.push_str("::");
        }
        text.push_str(&segment.ident.to_string());
    }
    text
}

/// The four underlying table clearers, by their exact qualifier: a bare
/// `reset_carrier_tls` name matches ~40 unrelated functions across the crates
/// (jit caches, arithmetic, var_fast, ...), so name-only matching is the false
/// positive class the review bounced.
const CLEARER_QUALIFIERS: &[&str] = &[
    "crate::emacs_core::eval",
    "crate::emacs_core::subr::leaf",
    "neovm_value::tagged::value",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResetClass {
    /// `carrier_tls::reset_carrier_tls`: the proof-returning funnel.
    Funnel,
    /// One of the four underlying table clearers.
    KnownClearer,
    /// Some other function that happens to share the name.
    Unrelated,
}

/// Classify a call/path whose last segment is `reset_carrier_tls` or
/// `clear_global_subr_table`.
fn classify(path: &syn::Path) -> Option<(String, ResetClass)> {
    let last = path.segments.last()?;
    let name = last.ident.to_string();
    let qualifier: Vec<String> = path
        .segments
        .iter()
        .take(path.segments.len().saturating_sub(1))
        .map(|segment| segment.ident.to_string())
        .collect();
    let rendered = render_path(path);
    if name == "clear_global_subr_table" {
        return Some((rendered, ResetClass::KnownClearer));
    }
    if name != "reset_carrier_tls" {
        return None;
    }
    if qualifier.iter().any(|segment| segment == "carrier_tls") {
        return Some((rendered, ResetClass::Funnel));
    }
    let qualifier = qualifier.join("::");
    let class = if CLEARER_QUALIFIERS.iter().any(|known| qualifier == *known) {
        ResetClass::KnownClearer
    } else {
        ResetClass::Unrelated
    };
    Some((rendered, class))
}

/// The callee path of a call, seeing through parentheses:
/// `(carrier_tls::reset_carrier_tls)()` and `f()` both resolve here.
fn callee_path(expr: &syn::Expr) -> Option<&syn::Path> {
    match expr {
        syn::Expr::Path(path) => Some(&path.path),
        syn::Expr::Paren(paren) => callee_path(&paren.expr),
        _ => None,
    }
}

/// Exact-segment `use` analysis. Never substring matching: several unrelated
/// modules own a path whose last segment is `reset_carrier_tls`.
fn collect_uses(tree: &syn::UseTree, prefix: &[String], hidden: &mut Vec<String>) {
    let joined = |segment: &str| {
        let mut parts: Vec<&str> = prefix.iter().map(String::as_str).collect();
        parts.push(segment);
        parts.join("::")
    };
    match tree {
        syn::UseTree::Path(path) => {
            let mut next = prefix.to_vec();
            next.push(path.ident.to_string());
            collect_uses(&path.tree, &next, hidden);
        }
        syn::UseTree::Name(name) => {
            // Only a carrier_tls import is in scope: dozens of unrelated
            // modules re-export a same-named reset of their own.
            if name.ident == "reset_carrier_tls"
                && prefix
                    .last()
                    .is_some_and(|segment| segment == "carrier_tls")
            {
                hidden.push(format!("use {}", joined("reset_carrier_tls")));
            }
        }
        syn::UseTree::Rename(rename) => {
            if rename.ident == "carrier_tls" {
                // `use …::carrier_tls as ct;` then `ct::reset_carrier_tls()`.
                hidden.push(format!(
                    "module alias: use {} as {}",
                    joined("carrier_tls"),
                    rename.rename
                ));
            } else if rename.ident == "reset_carrier_tls"
                && prefix
                    .last()
                    .is_some_and(|segment| segment == "carrier_tls")
            {
                hidden.push(format!(
                    "fn rename: use {} as {}",
                    joined("reset_carrier_tls"),
                    rename.rename
                ));
            }
        }
        syn::UseTree::Glob(_) => {
            if prefix
                .last()
                .is_some_and(|segment| segment == "carrier_tls")
            {
                hidden.push(format!("glob: use {}::*", prefix.join("::")));
            }
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                collect_uses(item, prefix, hidden);
            }
        }
    }
}

fn visibility_text(visibility: &syn::Visibility) -> String {
    match visibility {
        syn::Visibility::Inherited => "private".to_string(),
        syn::Visibility::Restricted(restricted) => {
            let mut text = String::from("restricted:");
            for segment in restricted.path.segments.iter() {
                text.push_str(&segment.ident.to_string());
            }
            text
        }
        syn::Visibility::Public(_) => "pub".to_string(),
    }
}

fn return_type_text(output: &syn::ReturnType) -> String {
    match output {
        syn::ReturnType::Default => "()".to_string(),
        syn::ReturnType::Type(_, ty) => match &**ty {
            syn::Type::Path(path) => path
                .path
                .segments
                .last()
                .map(|segment| segment.ident.to_string())
                .unwrap_or_default(),
            _ => "<complex>".to_string(),
        },
    }
}

fn tokens_name_reset(tokens: proc_macro2::TokenStream) -> bool {
    tokens.into_iter().any(|token| match token {
        proc_macro2::TokenTree::Ident(ident) => ident == "reset_carrier_tls",
        proc_macro2::TokenTree::Group(group) => tokens_name_reset(group.stream()),
        _ => false,
    })
}

impl Visit<'_> for ResetScanner {
    fn visit_item(&mut self, node: &syn::Item) {
        if item_is_test(node) {
            return;
        }
        visit::visit_item(self, node);
    }

    fn visit_expr(&mut self, node: &syn::Expr) {
        match node {
            syn::Expr::Call(call) => {
                // The callee is handled here and NOT re-visited as a value, so
                // a call is not also counted as a fn-pointer use.
                if let Some(path) = callee_path(&call.func) {
                    match classify(path) {
                        Some((text, ResetClass::Funnel)) => self.funnel_calls.push(text),
                        Some((text, ResetClass::KnownClearer)) => self.underlying_calls.push(text),
                        Some((_, ResetClass::Unrelated)) | None => {}
                    }
                }
                for arg in &call.args {
                    self.visit_expr(arg);
                }
            }
            syn::Expr::Paren(paren) => self.visit_expr(&paren.expr),
            syn::Expr::Path(path) => {
                if let Some((text, class)) = classify(&path.path) {
                    if class != ResetClass::Unrelated {
                        self.value_uses.push(text);
                    }
                }
            }
            syn::Expr::MethodCall(method_call) => {
                if method_call.method == "consume" {
                    self.consume_calls += 1;
                }
                visit::visit_expr(self, node);
            }
            other => visit::visit_expr(self, other),
        }
    }

    fn visit_item_use(&mut self, node: &syn::ItemUse) {
        collect_uses(&node.tree, &[], &mut self.hidden_imports);
        visit::visit_item_use(self, node);
    }

    fn visit_macro(&mut self, node: &syn::Macro) {
        if tokens_name_reset(node.tokens.clone()) {
            self.macro_mentions.push(render_path(&node.path));
        }
        visit::visit_macro(self, node);
    }

    fn visit_item_fn(&mut self, node: &syn::ItemFn) {
        if node.sig.ident == "reset_carrier_tls" {
            self.definitions.push((
                visibility_text(&node.vis),
                return_type_text(&node.sig.output),
            ));
        }
        visit::visit_item_fn(self, node);
    }
}

fn scan_source(source: &str) -> ResetScanner {
    let file = syn::parse_file(source).expect("tripwire probe must be valid Rust");
    let mut scanner = ResetScanner::default();
    scanner.visit_file(&file);
    scanner
}

/// Scan one production file. Unreadable/unparseable production sources are a
/// hard failure: a file the scan silently skips is a hole.
fn scan_file(path: &Path) -> ResetScanner {
    let source = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
    scan_source(&source)
}

fn violations(scanned: &BTreeMap<String, ResetScanner>) -> Vec<String> {
    let mut failures = Vec::new();

    // R1: the lint half of the fence is still denied at the crate root.
    let crate_root = crates_dir().join("neovm-eval").join("src").join("lib.rs");
    let lib = std::fs::read_to_string(&crate_root)
        .unwrap_or_else(|error| panic!("{} is unreadable: {error}", crate_root.display()));
    if !lib.contains("#![deny(unused_must_use)]") {
        failures.push(format!(
            "{CRATE_ROOT_FILE}: the carrier-TLS fence needs #![deny(unused_must_use)] \
             (a bare discard of the reinstall proof must be a hard error)"
        ));
    }

    // R2: the funnel exists exactly once, is module-scoped, and returns the
    // proof. A widened visibility or a proof-less signature re-opens the class.
    let funnel = scanned
        .get(FUNNEL_FILE)
        .unwrap_or_else(|| panic!("{FUNNEL_FILE} was not scanned"));
    let proof_definitions: Vec<&(String, String)> = funnel
        .definitions
        .iter()
        .filter(|(_, ret)| ret == "ClearedNativeTables")
        .collect();
    if funnel.definitions.len() != 1
        || proof_definitions.len() != 1
        || proof_definitions[0].0 != "restricted:super"
    {
        failures.push(format!(
            "{FUNNEL_FILE}: expected exactly one `fn reset_carrier_tls` with \
             `pub(super)` visibility returning ClearedNativeTables, found {:?}",
            funnel.definitions
        ));
    }

    // R3: every allowlisted file was observed and makes exactly its allowed
    // number of funnel calls.
    for (file, limit) in ALLOWED_CALLS {
        let Some(scanner) = scanned.get(*file) else {
            failures.push(format!("{file}: allowlisted file was not scanned"));
            continue;
        };
        if scanner.funnel_calls.len() != *limit {
            failures.push(format!(
                "{file}: {} carrier_tls::reset_carrier_tls calls, expected {limit} ({:?})",
                scanner.funnel_calls.len(),
                scanner.funnel_calls
            ));
        }
    }

    for (file, scanner) in scanned {
        let allowlisted = ALLOWED_CALLS.iter().any(|(allowed, _)| allowed == file);
        // R4: no non-allowlisted file calls the funnel.
        if !allowlisted && !scanner.funnel_calls.is_empty() {
            failures.push(format!(
                "{file}: calls carrier_tls::reset_carrier_tls ({:?}); use the funnel \
                 `Context::reset_carrier_tls_for_resume` instead",
                scanner.funnel_calls
            ));
        }
        // R5: only the funnel calls an underlying table clearer
        // (eval::reset_carrier_tls, subr::leaf::reset_carrier_tls,
        // neovm_value::tagged::value::reset_carrier_tls).
        if file != FUNNEL_FILE && !scanner.underlying_calls.is_empty() {
            failures.push(format!(
                "{file}: calls an underlying subr-table clearer directly ({:?}); only \
                 {FUNNEL_FILE} may, and it returns the reinstall proof",
                scanner.underlying_calls
            ));
        }
        // R6: a reset used as a value launders the call past the ratchet.
        if !scanner.value_uses.is_empty() {
            failures.push(format!(
                "{file}: names a reset_carrier_tls as a value ({:?}); a fn pointer or a \
                 parenthesized callee hides the call site",
                scanner.value_uses
            ));
        }
        // R7: no import may make the funnel or a clearer reachable by a short
        // name (glob, module alias, fn rename through carrier_tls, plain use).
        if !scanner.hidden_imports.is_empty() {
            failures.push(format!(
                "{file}: imports would hide a reset call ({:?})",
                scanner.hidden_imports
            ));
        }
        // R8: macro bodies are invisible to call detection; only the funnel's
        // own `reset_step!` wrappers may name the primitive.
        if file != FUNNEL_FILE && !scanner.macro_mentions.is_empty() {
            failures.push(format!(
                "{file}: names reset_carrier_tls inside a macro body ({:?})",
                scanner.macro_mentions
            ));
        }
        // R9: consume() is the abandon hole; only the installers and the two
        // funnel rows may call it, and consume is `pub(super)` so only
        // eval::green can even name it.
        let in_green = file
            .strip_prefix("neovm-eval/src/emacs_core/runtime/eval/green/")
            .is_some();
        if in_green {
            let allowed = ALLOWED_CONSUME
                .iter()
                .find(|(allowed, _)| allowed == file)
                .map(|(_, limit)| *limit)
                .unwrap_or(0);
            if scanner.consume_calls != allowed {
                failures.push(format!(
                    "{file}: {} consume() calls, expected {allowed} (only the installers and \
                     the funnel's rows may consume the reinstall proof)",
                    scanner.consume_calls
                ));
            }
        }
    }
    failures
}

#[test]
fn carrier_reset_goes_through_the_proof_returning_funnel() {
    let mut scanned = BTreeMap::new();
    for file in production_source_files() {
        let key = format!("{}/src/{}", file.crate_dir, file.relative);
        scanned.insert(key, scan_file(&file.path));
    }
    let failures = violations(&scanned);
    assert!(
        failures.is_empty(),
        "carrier-reset tripwire failures ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Synthetic rows: one per bypass the review named. Each parses a small source
// snippet and asserts the scanner flags it, so a future simplification of the
// scanner cannot quietly stop catching that shape.
// ---------------------------------------------------------------------------

const SNIPPET_ALIASES: &str = r#"
mod outer {
    fn a() {
        use super::carrier_tls::*;
        reset_carrier_tls();
    }
    fn b() {
        use super::carrier_tls as ct;
        ct::reset_carrier_tls();
    }
}
"#;

#[test]
fn glob_and_module_alias_imports_are_flagged() {
    let scanner = scan_source(SNIPPET_ALIASES);
    assert_eq!(
        scanner.hidden_imports.len(),
        2,
        "{:?}",
        scanner.hidden_imports
    );
    assert!(
        scanner
            .hidden_imports
            .iter()
            .any(|h| h.starts_with("glob:"))
    );
    assert!(
        scanner
            .hidden_imports
            .iter()
            .any(|h| h.starts_with("module alias:"))
    );
    // A bare same-named call is NOT an underlying clearer by name alone: the
    // ~40 unrelated resets would all be false positives. The glob import is
    // what the row catches here.
    // The aliased call itself is unclassifiable (its qualifier is `ct`), which
    // is why the IMPORT is the catch: the ratchet must not rely on the call
    // path naming carrier_tls once an alias exists.
    assert!(
        scanner
            .funnel_calls
            .iter()
            .all(|c| c != "ct::reset_carrier_tls")
    );
}

const SNIPPET_VALUE_USE: &str = r#"
mod outer {
    fn pointer() {
        let f: fn() = super::carrier_tls::reset_carrier_tls;
        f();
    }
    fn parenthesized() {
        (super::carrier_tls::reset_carrier_tls)();
    }
}
"#;

#[test]
fn fn_pointer_and_parenthesized_callee_are_flagged() {
    let scanner = scan_source(SNIPPET_VALUE_USE);
    assert!(
        scanner
            .value_uses
            .iter()
            .any(|u| u == "super::carrier_tls::reset_carrier_tls"),
        "{:?}",
        scanner.value_uses
    );
    // The parenthesized callee is still resolved as a funnel call.
    assert!(
        scanner
            .funnel_calls
            .iter()
            .any(|c| c == "super::carrier_tls::reset_carrier_tls"),
        "{:?}",
        scanner.funnel_calls
    );
}

const SNIPPET_MACRO: &str = r#"
mod outer {
    macro_rules! clear_tables {
        () => { super::carrier_tls::reset_carrier_tls() };
    }
    fn hidden() {
        clear_tables!();
    }
}
"#;

#[test]
fn macro_bodies_naming_the_primitive_are_flagged() {
    let scanner = scan_source(SNIPPET_MACRO);
    assert_eq!(
        scanner.macro_mentions.len(),
        1,
        "{:?}",
        scanner.macro_mentions
    );
}

const SNIPPET_PRIVATE_REEXPORT: &str = r#"
mod green {
    use carrier_tls::reset_carrier_tls;
    fn child() {
        super::reset_carrier_tls();
    }
}
"#;

#[test]
fn plain_use_of_the_primitive_is_flagged() {
    let scanner = scan_source(SNIPPET_PRIVATE_REEXPORT);
    assert_eq!(
        scanner.hidden_imports.len(),
        1,
        "{:?}",
        scanner.hidden_imports
    );
}

const SNIPPET_UNRELATED_RENAME: &str = r#"
fn unrelated() {
    use neovm_value::tagged::gc::reset_carrier_tls as reset_gc;
    reset_gc();
}
"#;

#[test]
fn unrelated_rename_is_not_a_false_positive() {
    let scanner = scan_source(SNIPPET_UNRELATED_RENAME);
    assert!(
        scanner.hidden_imports.is_empty(),
        "{:?}",
        scanner.hidden_imports
    );
}

const SNIPPET_DEFINITION: &str = r#"
pub(super) fn reset_carrier_tls() -> ClearedNativeTables { mint() }
"#;

#[test]
fn definition_signature_is_visible_to_the_scanner() {
    let scanner = scan_source(SNIPPET_DEFINITION);
    assert_eq!(
        scanner.definitions,
        vec![(
            "restricted:super".to_string(),
            "ClearedNativeTables".to_string()
        )]
    );
}
