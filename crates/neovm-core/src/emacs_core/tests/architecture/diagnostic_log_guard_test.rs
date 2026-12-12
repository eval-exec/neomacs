//! Production code may call the Lisp printer only from an allowlisted module.
//!
//! `print_value` follows GNU `prin1`. With `print-circle` nil a shared vector
//! expands as a tree, so a log that prints one value can hang the process.
//! `TaggedValue` has no `Display` impl: `{}` and `.to_string()` do not compile.
//! Logs call `diagnostic_repr`. Lisp-visible text calls `print_value` from a
//! printer module, or from one named function this file audits.
//!
//! The scan does not look at macro context and does not follow helpers. Every
//! call, path, `macro_rules` body, and macro token whose last segment is a
//! printer name is a violation, except in an allowlisted module or an audited
//! function. `use ... as` of a printer name fails closed even when the alias
//! is unused. A plain `pub use` of the same name does not: the call site still
//! has to be allowlisted. A glob of `print` or `error_format` fails closed.
//!
//! `restricted_lisp`'s local `fn prin1(bits: usize)` is the GC oracle's own
//! printer, not `print_value`. Bare `prin1` in that tree is not a violation.
//! `print_value` there still is.

use std::collections::{HashMap, HashSet};

use proc_macro2::{TokenStream, TokenTree};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

/// `(path suffix, function name)`. The function may call the Lisp printer.
/// The rest of the file may not. `command_loop.rs` is not allowlisted as a file:
/// `command_value_for_log` stays a violation.
const AUDITED_FUNCTIONS: &[(&str, &str)] = &[
    ("commands/keyboard/command_loop.rs", "recursive_edit"),
    ("lisp/load/mod.rs", "format_eval_error_in_state"),
    (
        "display/display/mod.rs",
        "invalid_get_device_terminal_error",
    ),
    (
        "display/display/mod.rs",
        "format_get_device_terminal_arg_eval",
    ),
    ("display/image/mod.rs", "validate_image_area"),
    ("display/image/mod.rs", "image_load_identity"),
    ("display/image/mod.rs", "builtin_put_image"),
    ("display/image/mod.rs", "builtin_insert_image"),
    ("display/image/mod.rs", "builtin_image_type"),
    ("display/xfaces/mod.rs", "invalid_get_device_terminal_error"),
    ("display/xfaces/mod.rs", "builtin_face_id"),
    ("lisp/cl_lib/mod.rs", "seq_collect_concat_arg"),
    ("lisp/cl_lib/mod.rs", "builtin_seq_subseq"),
    ("lisp/cl_lib/mod.rs", "builtin_seq_concatenate"),
    ("lisp/cl_lib/mod.rs", "builtin_cl_map"),
    ("lisp/native/builtins/treesit.rs", "expand_pattern_value"),
    ("lisp/native/builtins/treesit.rs", "expand_query_value"),
    ("runtime/bytecode/opcode.rs", "disasm_value_text"),
    ("runtime/bytecode/opcode.rs", "jump_table_text"),
    ("runtime/bytecode/opcode.rs", "disasm_constant"),
    ("runtime/bytecode/chunk.rs", "disassemble"),
    ("runtime/debug/mod.rs", "describe_function"),
    ("runtime/debug/mod.rs", "describe_variable"),
    (
        "runtime/eval/special_forms.rs",
        "sf_condition_case_value_named",
    ),
    ("lisp/native/builtins/selection_step.rs", "selection_text"),
    ("lisp/native/builtins/selection_step.rs", "routed_set"),
    (
        "lisp/native/builtins/stubs.rs",
        "direct_neomacs_clipboard_set",
    ),
    (
        "lisp/native/builtins/stubs.rs",
        "direct_neomacs_primary_selection_set",
    ),
    ("runtime/eval/data/command_loop.rs", "dribble_event"),
    ("display/xdisp/mod.rs", "snapshot_request_from_args"),
    ("display/xdisp/mod.rs", "log_invalid_face_references"),
    ("display/xdisp/mode_line_flow.rs", "handle_error"),
    ("lisp/load/mod.rs", "from_printed"),
    ("lisp/native/builtins/misc_pure.rs", "add_to_log_printed"),
    (
        "display/xdisp/mod.rs",
        "invalid_named_face_diagnostics_in_buffer_region",
    ),
    ("commands/interactive/mod.rs", "interactive_visible_arg"),
    ("runtime/eval/command_error.rs", "error_data_message"),
    (
        "runtime/eval/command_error.rs",
        "command_error_default_report",
    ),
    ("runtime/eval/signal_dispatch.rs", "skip_debugger"),
    ("runtime/eval/command_loop.rs", "log_finalizer_failure"),
    ("system/fileio/mod.rs", "auto_save_error"),
    ("lisp/native/builtins/misc_pure.rs", "builtin_message"),
    ("lisp/native/builtins/mod.rs", "message_traced"),
    ("system/fileio/mod.rs", "write_region_completion_message"),
    ("lisp/native/builtins/misc_pure.rs", "builtin_message_box"),
    (
        "lisp/native/builtins/misc_pure.rs",
        "builtin_message_or_box",
    ),
    ("lisp/native/builtins/symbols.rs", "builtin_handler_bind_1"),
    ("neovm-worker/src/lib.rs", "execute_elisp"),
];

fn module_allowlisted(relative: &str) -> bool {
    relative.contains("/emacs_core/lisp/print/")
        || relative.ends_with("lisp/native/builtins/misc_eval.rs")
        || relative.ends_with("lisp/native/builtins/strings.rs")
        || relative.ends_with("runtime/eval/subrs.rs")
}

fn skipped_test_filename(relative: &str) -> bool {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    name.ends_with("_test.rs") || name == "tests.rs"
}

fn ident_text(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

fn path_segments(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|segment| ident_text(&segment.ident.to_string()).to_string())
        .collect()
}

fn is_allowlisted_name(name: &str) -> bool {
    matches!(
        name,
        "diagnostic_repr"
            | "diagnostic_princ_text"
            | "format_symbol_name_for_diagnostic"
            | "diagnostic_signal_data"
            | "diagnostic_command_message"
            | "diagnostic_flow"
            | "diagnostic_symbol_string"
    )
}

/// A public function in a printer module whose body may call the printer.
/// `map_flow` turns a blocked thread into a user-visible error string.
///
/// `format_` is not a prefix. A new `format_for_log` is a neutral wrapper.
/// The names below are the printer's real `format_*` surfaces.
fn known_printer_surface(name: &str) -> bool {
    is_forbidden_name(name)
        || is_allowlisted_name(name)
        || name.starts_with("print")
        || explicit_format_surface(name)
        || name.starts_with("builtin_")
        || name.starts_with("install_")
        || name.starts_with("reset_")
        || name == "map_flow"
        // The two sinks `print_error_message` writes through. Named, not a
        // prefix: a new `princ` wrapper is still a neutral printer.
        || matches!(name, "write_princ" | "write_prin1")
        // A TLS fingerprint mixes counters; it is not printer text.
        || name == "carrier_tls_fingerprint"
}

fn explicit_format_surface(name: &str) -> bool {
    matches!(
        name,
        "format_float_with_output_format"
            | "format_float_with_options"
            | "format_lisp_string_bytes_inner_emacs"
            | "format_lisp_string_bytes_inner"
            | "format_lisp_string_emacs"
            | "format_lisp_string_bytes_emacs"
            | "format_lisp_string_bytes_diagnostic_prefix"
            | "format_opaque_handle_in_state"
            | "format_window_handle_in_state"
            | "format_eval_error"
    )
}

fn is_forbidden_name(name: &str) -> bool {
    if is_allowlisted_name(name) {
        return false;
    }
    name == "print_value"
        || name.starts_with("print_value_")
        || name == "prin1"
        || name == "prin1_to_string"
        || name.starts_with("format_signal_data")
        || name.starts_with("format_flow")
        || name.starts_with("format_eval_result")
        || (name.ends_with("_with_eval")
            && (name.starts_with("print") || name.starts_with("format_")))
        || name == "builtin_error_message_string"
        || name == "builtin_prin1"
        || name.starts_with("builtin_prin1_")
        || name == "builtin_format_message"
        || name == "builtin_format_message_slice"
        || name == "builtin_format"
        || name == "builtin_format_slice"
        || name == "format_value_bytes_in_state_with_options"
        || name == "format_value_bytes_in_state_with_options_indexed"
        || matches!(
            name,
            "as_lisp_text"
                | "into_lisp_text"
                | "from_printer"
                | "into_lisp_bytes"
                | "into_protocol_string"
                | "builtin_message"
                | "builtin_princ"
                | "builtin_print"
        )
}

/// Audited producers that return printer text. Calling one is not itself a
/// violation. Binding or logging the result is, the same way an extractor is.
fn printer_text_producer(name: &str) -> bool {
    matches!(
        name,
        "expand_pattern_value"
            | "disasm_value_text"
            | "jump_table_text"
            | "describe_function"
            | "describe_variable"
            | "selection_text"
            | "error_data_message"
    )
}

fn local_oracle_prin1(relative: &str, segments: &[String]) -> bool {
    relative.contains("/tagged/gc/mutator_registration/restricted_lisp")
        && segments.last().is_some_and(|name| name == "prin1")
        && !segments
            .iter()
            .any(|segment| segment == "print" || segment == "error_format")
}

fn paths_in(tokens: TokenStream, out: &mut Vec<(Vec<String>, usize)>) {
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    let mut index = 0;
    while index < trees.len() {
        match &trees[index] {
            TokenTree::Group(group) => {
                paths_in(group.stream(), out);
                index += 1;
            }
            TokenTree::Ident(ident) => {
                let mut segments = vec![ident_text(&ident.to_string()).to_string()];
                let mut line = ident.span().start().line;
                let mut next = index + 1;
                while next + 2 < trees.len()
                    && matches!(&trees[next], TokenTree::Punct(punct) if punct.as_char() == ':')
                    && matches!(&trees[next + 1], TokenTree::Punct(punct) if punct.as_char() == ':')
                {
                    let TokenTree::Ident(segment) = &trees[next + 2] else {
                        break;
                    };
                    segments.push(ident_text(&segment.to_string()).to_string());
                    line = segment.span().start().line;
                    next += 3;
                }
                out.push((segments, line));
                index = next;
            }
            _ => index += 1,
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

struct PrinterAllowlistScan<'a> {
    relative: &'a str,
    violations: Vec<String>,
    fn_stack: Vec<String>,
    aliases: HashMap<String, String>,
    module_allowlisted: bool,
    /// Forbidden printer names seen in the function currently being visited.
    /// An allowlisted module records these so a neutral `pub fn` can be named.
    active_forbidden: Vec<String>,
    /// Second pass: report callers of neutral wrappers found in this file.
    wrapper_names: Vec<String>,
    wrapper_pass: bool,
    /// Locals assigned from printer text (or a macro that expands a printer).
    /// Logging one later is a hoisted sink even inside an audited function.
    tainted_locals: HashSet<String>,
    /// Printer producer that tainted each local (`describe_function` and the
    /// other `LispPrinted` returns). A later log of the local names the producer.
    taint_sources: HashMap<String, Vec<String>>,
    /// The `let` binding currently being visited, if any.
    current_local: Option<Vec<String>>,
    current_local_tainted: bool,
    /// Inside a trait impl: an impl method is reachable through the trait even
    /// without a written `pub`.
    in_trait_impl: bool,
    /// First pass, allowlisted modules: which functions call a printer directly.
    fn_direct_forbidden: HashMap<String, bool>,
    /// Callees named from each function, so a private helper taints its caller.
    fn_callees: HashMap<String, Vec<String>>,
    fn_reachable: HashMap<String, bool>,
}

fn is_log_macro(path: &syn::Path) -> bool {
    let segments = path_segments(path);
    let last = segments.last().map(String::as_str).unwrap_or("");
    segments
        .iter()
        .any(|segment| segment == "tracing" || segment == "log")
        // A bare import is still the same macro: `use tracing::error; error!(..)`.
        || matches!(
            last,
            "eprint" | "eprintln" | "print" | "println" | "dbg" | "event"
                | "error" | "warn" | "info" | "debug" | "trace"
        )
}

fn collect_pat_idents(pat: &syn::Pat, out: &mut Vec<String>) {
    match pat {
        syn::Pat::Ident(ident) => out.push(ident_text(&ident.ident.to_string()).to_string()),
        syn::Pat::Type(typed) => collect_pat_idents(&typed.pat, out),
        _ => {}
    }
}

fn unconditional_log_sink(name: &str) -> bool {
    matches!(
        name,
        "as_lisp_text"
            | "into_lisp_text"
            | "into_lisp_string"
            | "from_printer"
            | "into_lisp_bytes"
            | "into_protocol_string"
    )
}

impl PrinterAllowlistScan<'_> {
    fn excepted(&self) -> bool {
        let Some(func) = self.fn_stack.last() else {
            return false;
        };
        AUDITED_FUNCTIONS
            .iter()
            .any(|(suffix, name)| self.relative.ends_with(suffix) && func == name)
    }

    fn resolved<'b>(&'b self, name: &'b str) -> &'b str {
        self.aliases.get(name).map(String::as_str).unwrap_or(name)
    }

    fn violation_name(&self, segments: &[String]) -> Option<String> {
        let last = segments.last()?;
        if local_oracle_prin1(self.relative, segments) {
            return None;
        }
        let resolved = self.resolved(last);
        let aliased = self.aliases.contains_key(last);
        if is_allowlisted_name(resolved) && !aliased {
            return None;
        }
        if aliased && is_forbidden_name(resolved) {
            return Some(format!("{last} (alias of {resolved})"));
        }
        if is_forbidden_name(resolved) {
            return Some(resolved.to_string());
        }
        if segments.iter().any(|segment| segment == "error_format") {
            return Some(last.clone());
        }
        None
    }

    fn push_violation(&mut self, name: &str, line: usize) {
        let func = self
            .fn_stack
            .last()
            .map(String::as_str)
            .unwrap_or("<module>");
        self.violations
            .push(format!("{}:{line}: `{name}` in `{func}`", self.relative));
    }

    fn note_segments(&mut self, segments: &[String], line: usize) {
        if !self.wrapper_pass && self.module_allowlisted {
            if let Some(last) = segments.last().cloned()
                && let Some(func) = self.fn_stack.last().cloned()
            {
                self.fn_callees.entry(func).or_default().push(last);
            }
        }
        if self.wrapper_pass {
            let Some(last) = segments.last() else {
                return;
            };
            if self.wrapper_names.iter().any(|name| name == last) && !self.excepted() {
                self.push_violation(&format!("calls neutral printer wrapper {last}"), line);
            }
            return;
        }
        // A `let` binding fed by printer text (or another tainted local) is a
        // hoisted sink if a log macro later reads it.
        if self.current_local.is_some()
            && let Some(last) = segments.last()
        {
            let last = self.resolved(last).to_string();
            let producer = printer_text_producer(&last);
            if is_forbidden_name(&last)
                || unconditional_log_sink(&last)
                || producer
                || self.tainted_locals.contains(&last)
                || segments.iter().any(|segment| segment == "error_format")
            {
                self.current_local_tainted = true;
                if producer {
                    self.remember_producer(&last);
                }
            }
        }
        let Some(name) = self.violation_name(segments) else {
            return;
        };
        if self.module_allowlisted {
            self.active_forbidden.push(name);
            return;
        }
        if self.excepted() {
            return;
        }
        self.push_violation(&name, line);
    }

    /// Remember which printer producer fed the `let` or assignment in progress.
    fn remember_producer(&mut self, producer: &str) {
        let Some(locals) = self.current_local.clone() else {
            return;
        };
        for local in locals {
            if local.starts_with('<') {
                continue;
            }
            self.taint_sources
                .entry(local)
                .or_default()
                .push(producer.to_string());
        }
    }

    /// A log of a tainted local names both the local and the producer that filled it.
    fn report_hoisted(&mut self, local: &str, line: usize) {
        self.push_violation(&format!("logs hoisted printer text `{local}`"), line);
        let sources = self.taint_sources.get(local).cloned().unwrap_or_default();
        for source in sources {
            self.push_violation(&source, line);
        }
    }

    fn note_log_macro(&mut self, tokens: TokenStream, fallback_line: usize) {
        let mut paths = Vec::new();
        paths_in(tokens.clone(), &mut paths);
        // A macro that renders through an allowlisted bounded diagnostic is
        // safe even when it reads a tainted local.
        let bounded = paths.iter().any(|(segments, _)| {
            segments
                .last()
                .is_some_and(|name| is_allowlisted_name(name))
        });
        for (segments, line) in &paths {
            let line = if *line == 0 { fallback_line } else { *line };
            if let Some(name) = self.violation_name(segments) {
                self.push_violation(&name, line);
                continue;
            }
            if let Some(last) = segments.last()
                && (unconditional_log_sink(last) || printer_text_producer(last))
            {
                self.push_violation(last, line);
            }
            if !bounded
                && let Some(last) = segments.last()
                && self.tainted_locals.contains(last)
            {
                let local = last.clone();
                self.report_hoisted(&local, line);
            }
        }
        if bounded {
            return;
        }
        // Inline format captures (`tracing::error!("{text}")`) are literals,
        // not path tokens.
        let tainted: Vec<String> = self.tainted_locals.iter().cloned().collect();
        for token in tokens {
            if let TokenTree::Literal(literal) = token {
                let text = literal.to_string();
                for name in &tainted {
                    if text.contains(&format!("{{{name}}}")) || text.contains(&format!("{{{name}:"))
                    {
                        let line = literal.span().start().line;
                        self.report_hoisted(name, line);
                    }
                }
            }
        }
    }

    fn note_tokens(&mut self, tokens: TokenStream, fallback_line: usize) {
        let mut paths = Vec::new();
        paths_in(tokens, &mut paths);
        for (segments, line) in paths {
            let line = if line == 0 { fallback_line } else { line };
            self.note_segments(&segments, line);
        }
    }

    fn enter_fn(&mut self, name: String, reachable: bool, visit: impl FnOnce(&mut Self)) {
        let saved = std::mem::take(&mut self.active_forbidden);
        let saved_tainted = std::mem::take(&mut self.tainted_locals);
        let saved_sources = std::mem::take(&mut self.taint_sources);
        let saved_current = self.current_local.take();
        let saved_local_tainted = std::mem::replace(&mut self.current_local_tainted, false);
        self.fn_stack.push(name.clone());
        visit(self);
        self.tainted_locals = saved_tainted;
        self.taint_sources = saved_sources;
        self.current_local = saved_current;
        self.current_local_tainted = saved_local_tainted;
        let found = std::mem::replace(&mut self.active_forbidden, saved);
        self.fn_stack.pop();
        let direct = !found.is_empty();
        if !self.wrapper_pass && self.module_allowlisted {
            self.fn_direct_forbidden.insert(name.clone(), direct);
            self.fn_reachable.insert(name.clone(), reachable);
            self.fn_callees.entry(name.clone()).or_default();
        }
        // Any function (private, inherent or trait method) in a printer module
        // is a potential wrapper: a full printer with a neutral name must be
        // named so its callers are checked.
        if self.wrapper_pass
            || !self.module_allowlisted
            || !reachable
            || known_printer_surface(&name)
            || !direct
        {
            return;
        }
        self.violations.push(format!(
            "{}: neutral printer wrapper `{name}`",
            self.relative
        ));
        self.wrapper_names.push(name);
    }

    fn note_use(&mut self, tree: &syn::UseTree, prefix: &[String], line: usize) {
        match tree {
            syn::UseTree::Path(path) => {
                let mut next = prefix.to_vec();
                next.push(ident_text(&path.ident.to_string()).to_string());
                self.note_use(&path.tree, &next, line);
            }
            syn::UseTree::Name(_) => {}
            syn::UseTree::Rename(rename) => {
                let original = ident_text(&rename.ident.to_string()).to_string();
                let alias = ident_text(&rename.rename.to_string()).to_string();
                let mut segments = prefix.to_vec();
                segments.push(original);
                if let Some(name) = self.violation_name(&segments) {
                    self.violations.push(format!(
                        "{}:{line}: `{alias}` renames `{name}`",
                        self.relative
                    ));
                    self.aliases.insert(alias, name);
                }
            }
            syn::UseTree::Glob(_) => {
                if prefix
                    .iter()
                    .any(|segment| segment == "print" || segment == "error_format")
                {
                    let imported = prefix.last().map(String::as_str).unwrap_or("?");
                    self.violations.push(format!(
                        "{}:{line}: glob import of `{imported}`",
                        self.relative
                    ));
                }
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.note_use(item, prefix, line);
                }
            }
        }
    }
}

impl<'ast> Visit<'ast> for PrinterAllowlistScan<'_> {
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

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if test_only(&item.attrs) {
            return;
        }
        let reachable = !matches!(item.vis, syn::Visibility::Inherited);
        self.enter_fn(item.sig.ident.to_string(), reachable, |scan| {
            visit::visit_item_fn(scan, item);
        });
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if test_only(&item.attrs) {
            return;
        }
        let reachable = self.in_trait_impl || !matches!(item.vis, syn::Visibility::Inherited);
        self.enter_fn(item.sig.ident.to_string(), reachable, |scan| {
            visit::visit_impl_item_fn(scan, item);
        });
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let saved = self.in_trait_impl;
        self.in_trait_impl = item.trait_.is_some();
        visit::visit_item_impl(self, item);
        self.in_trait_impl = saved;
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        if test_only(&item.attrs) {
            return;
        }
        self.enter_fn(item.sig.ident.to_string(), true, |scan| {
            visit::visit_trait_item_fn(scan, item);
        });
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        self.note_segments(&path_segments(&expr.path), expr.span().start().line);
        visit::visit_expr_path(self, expr);
    }

    fn visit_expr_assign(&mut self, expr: &'ast syn::ExprAssign) {
        let target = path_ident(&expr.left);
        if let Some(target) = target {
            let saved_current = self.current_local.take();
            let saved_tainted = std::mem::replace(&mut self.current_local_tainted, false);
            self.current_local = Some(vec![target.clone()]);
            visit::visit_expr_assign(self, expr);
            if self.current_local_tainted {
                self.tainted_locals.insert(target);
            }
            self.current_local = saved_current;
            self.current_local_tainted = saved_tainted;
        } else {
            visit::visit_expr_assign(self, expr);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let name = ident_text(&call.method.to_string()).to_string();
        self.note_segments(std::slice::from_ref(&name), call.method.span().start().line);
        if matches!(name.as_str(), "push_str" | "extend") {
            let saved_current = self.current_local.take();
            let saved_tainted = std::mem::replace(&mut self.current_local_tainted, false);
            self.current_local = Some(vec!["<push>".to_string()]);
            for arg in &call.args {
                self.visit_expr(arg);
            }
            let args_tainted = self.current_local_tainted;
            self.current_local = saved_current;
            self.current_local_tainted = saved_tainted;
            self.visit_expr(&call.receiver);
            if args_tainted && let Some(ident) = path_ident(&call.receiver) {
                self.tainted_locals.insert(ident);
            }
            return;
        }
        // `write_to` is a real method on terminals and images. It is a printer
        // sink only when the receiver is printer text (`print_value(v).write_to`).
        if name == "write_to" && expr_mentions_printer(&call.receiver, &self.tainted_locals) {
            self.push_violation("write_to", call.method.span().start().line);
            taint_path_idents(&call.args, &mut self.tainted_locals);
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if self.wrapper_pass {
            self.note_tokens(mac.tokens.clone(), mac.span().start().line);
            return;
        }
        if is_log_macro(&mac.path) {
            self.note_log_macro(mac.tokens.clone(), mac.span().start().line);
            return;
        }
        // `format!`/`write!`/`format_args!` that expand a printer taint the
        // binding (or the write! target) they produce.
        let mut paths = Vec::new();
        paths_in(mac.tokens.clone(), &mut paths);
        let expands_printer = paths.iter().any(|(segments, _)| {
            segments.last().is_some_and(|last| {
                let last = self.resolved(last);
                is_forbidden_name(last)
                    || unconditional_log_sink(last)
                    || printer_text_producer(last)
                    || self.tainted_locals.contains(last)
            })
        });
        if expands_printer {
            if self.current_local.is_some() {
                self.current_local_tainted = true;
            }
            if let Some(target) = mac
                .tokens
                .clone()
                .into_iter()
                .find_map(|token| match token {
                    TokenTree::Ident(ident) => Some(ident_text(&ident.to_string()).to_string()),
                    _ => None,
                })
            {
                self.tainted_locals.insert(target);
            }
        }
        if !self.excepted() && !self.module_allowlisted {
            self.note_tokens(mac.tokens.clone(), mac.span().start().line);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if test_only(&local.attrs) {
            return;
        }
        let mut names = Vec::new();
        collect_pat_idents(&local.pat, &mut names);
        let saved_current = self.current_local.take();
        let saved_tainted = std::mem::replace(&mut self.current_local_tainted, false);
        if !names.is_empty() {
            self.current_local = Some(names.clone());
        }
        visit::visit_local(self, local);
        let tainted = std::mem::replace(&mut self.current_local_tainted, saved_tainted);
        self.current_local = saved_current;
        if tainted {
            self.tainted_locals.extend(names);
        }
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if test_only(&item.attrs) {
            return;
        }
        // An exported `macro_rules!` body is copied to call sites outside this
        // module; an extractor in it is a latent log sink wherever it expands.
        // Internal registration macros (subrs.rs) only name subrs.
        if !item
            .attrs
            .iter()
            .any(|attr| attr.path().is_ident("macro_export"))
        {
            return;
        }
        let mut paths = Vec::new();
        paths_in(item.mac.tokens.clone(), &mut paths);
        for (segments, line) in paths {
            if let Some(name) = self.violation_name(&segments) {
                self.push_violation(&format!("macro_rules body: {name}"), line);
            } else if let Some(last) = segments.last()
                && unconditional_log_sink(last)
            {
                self.push_violation(&format!("macro_rules body: {last}"), line);
            }
        }
        visit::visit_item_macro(self, item);
    }

    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        if self.wrapper_pass {
            if let syn::Meta::List(list) = &attr.meta {
                self.note_tokens(list.tokens.clone(), attr.span().start().line);
            }
            return;
        }
        if !self.excepted()
            && let syn::Meta::List(list) = &attr.meta
        {
            self.note_tokens(list.tokens.clone(), attr.span().start().line);
        }
        visit::visit_attribute(self, attr);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        if self.wrapper_pass || test_only(&item.attrs) {
            return;
        }
        self.note_use(&item.tree, &[], item.span().start().line);
    }
}

fn walk_rust_sources(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk_rust_sources(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
    out
}

fn path_ident(expr: &syn::Expr) -> Option<String> {
    let syn::Expr::Path(path) = expr else {
        return None;
    };
    if path.path.segments.len() != 1 {
        return None;
    }
    Some(ident_text(&path.path.segments[0].ident.to_string()).to_string())
}

fn expr_mentions_printer(expr: &syn::Expr, tainted: &HashSet<String>) -> bool {
    struct Walk<'a> {
        tainted: &'a HashSet<String>,
        hit: bool,
    }
    impl Visit<'_> for Walk<'_> {
        fn visit_expr_path(&mut self, expr: &syn::ExprPath) {
            if let Some(last) = expr.path.segments.last() {
                let name = ident_text(&last.ident.to_string()).to_string();
                if is_forbidden_name(&name)
                    || printer_text_producer(&name)
                    || self.tainted.contains(&name)
                {
                    self.hit = true;
                }
            }
            visit::visit_expr_path(self, expr);
        }

        fn visit_expr_method_call(&mut self, call: &syn::ExprMethodCall) {
            let name = ident_text(&call.method.to_string()).to_string();
            if is_forbidden_name(&name)
                || unconditional_log_sink(&name)
                || printer_text_producer(&name)
            {
                self.hit = true;
            }
            visit::visit_expr_method_call(self, call);
        }
    }
    let mut walk = Walk {
        tainted,
        hit: false,
    };
    walk.visit_expr(expr);
    walk.hit
}

fn taint_path_idents(
    args: &syn::punctuated::Punctuated<syn::Expr, syn::token::Comma>,
    tainted: &mut HashSet<String>,
) {
    for arg in args {
        if let Some(name) = path_ident(arg) {
            tainted.insert(name);
        }
        if let syn::Expr::Reference(reference) = arg
            && let Some(name) = path_ident(&reference.expr)
        {
            tainted.insert(name);
        }
    }
}

fn settle_indirect_wrappers(scan: &mut PrinterAllowlistScan<'_>) {
    if !scan.module_allowlisted {
        return;
    }
    let mut tainted: HashSet<String> = scan
        .fn_direct_forbidden
        .iter()
        .filter(|(_, direct)| **direct)
        .map(|(name, _)| name.clone())
        .collect();
    loop {
        let mut grew = false;
        let names: Vec<String> = scan.fn_callees.keys().cloned().collect();
        for name in names {
            if tainted.contains(&name) {
                continue;
            }
            let calls_tainted = scan
                .fn_callees
                .get(&name)
                .is_some_and(|callees| callees.iter().any(|callee| tainted.contains(callee)));
            if calls_tainted {
                tainted.insert(name);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    for name in tainted {
        let reachable = scan.fn_reachable.get(&name).copied().unwrap_or(false);
        if !reachable
            || known_printer_surface(&name)
            || scan.wrapper_names.iter().any(|wrapper| wrapper == &name)
        {
            continue;
        }
        scan.violations.push(format!(
            "{}: neutral printer wrapper `{name}`",
            scan.relative
        ));
        scan.wrapper_names.push(name);
    }
}

fn scan_source(relative: &str, source: &str) -> Vec<String> {
    let parsed =
        syn::parse_file(source).unwrap_or_else(|error| panic!("parse {relative}: {error}"));
    let mut scan = PrinterAllowlistScan {
        relative,
        violations: Vec::new(),
        fn_stack: Vec::new(),
        aliases: HashMap::new(),
        module_allowlisted: module_allowlisted(relative),
        active_forbidden: Vec::new(),
        wrapper_names: Vec::new(),
        wrapper_pass: false,
        tainted_locals: HashSet::new(),
        taint_sources: HashMap::new(),
        current_local: None,
        current_local_tainted: false,
        in_trait_impl: false,
        fn_direct_forbidden: HashMap::new(),
        fn_callees: HashMap::new(),
        fn_reachable: HashMap::new(),
    };
    scan.visit_file(&parsed);
    settle_indirect_wrappers(&mut scan);
    if !scan.wrapper_names.is_empty() {
        scan.wrapper_pass = true;
        scan.visit_file(&parsed);
    }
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
    for file in files
        .iter()
        .filter(|file| !file.is_test_path() && !skipped_test_filename(&file.relative))
    {
        let relative = file.workspace_relative();
        let source = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.path.display()));
        violations.extend(scan_source(&relative, &source));
    }
    let root = super::architecture_production_source_roots::workspace_root();
    for crate_dir in ["neomacs", "neovm-worker"] {
        let src = root.join("crates").join(crate_dir).join("src");
        for entry in walk_rust_sources(&src) {
            let relative = format!(
                "{crate_dir}/src/{}",
                entry
                    .strip_prefix(&src)
                    .unwrap_or(&entry)
                    .to_string_lossy()
                    .replace('\\', "/")
            );
            if skipped_test_filename(&relative) || relative.contains("/tests/") {
                continue;
            }
            let source = std::fs::read_to_string(&entry)
                .unwrap_or_else(|error| panic!("read {}: {error}", entry.display()));
            violations.extend(scan_source(&relative, &source));
        }
    }
    assert!(
        violations.is_empty(),
        "Lisp printers belong in an allowlisted module or an audited function:\n{}",
        violations.join("\n")
    );
}

/// The six shapes the denylist missed, plus a `print` path that is not a printer.
#[test]
fn the_scan_rejects_printer_calls_outside_allowlisted_modules() {
    let source = r#"
        pub use crate::emacs_core::print::print_value;
        use crate::print::print_value as aliased_printer;
        use crate::emacs_core::error_format::*;
        fn format_helper(value: i32) -> String {
            format!("{}", print_value(&value))
        }
        fn map_helper(values: &[i32]) -> Vec<String> {
            values.iter().map(print_value).collect()
        }
        #[macro_export]
        macro_rules! printer_mac {
            ($value:expr) => {
                print_value_from_macro_body($value)
            };
        }
        fn neutral_render(value: i32) -> String {
            print_value(&value)
        }
        fn outer_hop(value: i32) -> String {
            neutral_render(value)
        }
        fn outer_again(value: i32) -> String {
            outer_hop(value)
        }
        fn hoisted_render(value: i32) {
            let rendered = print_value(&value);
            tracing::debug!("{rendered}");
        }
        fn calls_alias(value: i32) {
            aliased_printer(&value);
        }
        fn calls_prin1(value: i32) {
            prin1(&value);
            prin1_to_string(&value);
        }
        fn not_a_diagnostic() {
            error_format::carrier_tls_fingerprint(1);
        }
        fn ok_log(value: i32) {
            let _ = diagnostic_repr(&value);
            let _ = format_symbol_name_for_diagnostic(value);
            let _ = diagnostic_signal_data(&value);
            let _ = diagnostic_flow(&value);
            let _ = diagnostic_symbol_string(&value);
            let _ = print::PrintOptions::default();
            let _ = builtin_merge_face_attribute_with_eval(&value);
            let _ = finish_format_mode_line_in_state_with_eval(&value);
            let _ = normalize_face_attr_for_set_with_eval(&value);
        }
    "#;
    let violations = scan_source("fixture.rs", source);
    let text = violations.join("\n");
    assert!(
        text.contains("format_helper"),
        "format! in a helper must be reported:\n{text}"
    );
    assert!(
        text.contains("map_helper"),
        ".map(print_value) must be reported:\n{text}"
    );
    assert!(
        text.contains("aliased_printer"),
        "a use-as rename must be reported even before the call:\n{text}"
    );
    assert!(
        text.contains("print_value_from_macro_body"),
        "a macro_rules body must be reported:\n{text}"
    );
    assert!(
        text.contains("neutral_render"),
        "a two-hop helper's own print_value call must be reported:\n{text}"
    );
    assert!(
        !text.contains("outer_hop") && !text.contains("outer_again"),
        "the scan must not depend on helper hops:\n{text}"
    );
    assert!(
        text.contains("hoisted_render"),
        "a hoisted print_value must be reported:\n{text}"
    );
    assert!(
        text.contains("prin1_to_string"),
        "prin1_to_string must be reported:\n{text}"
    );
    assert!(
        text.contains("glob import"),
        "a glob of error_format must fail closed:\n{text}"
    );
    assert!(
        text.contains("carrier_tls_fingerprint"),
        "error_format paths must fail closed:\n{text}"
    );
    assert!(
        !text.contains("ok_log"),
        "diagnostic names, PrintOptions, and unrelated *_with_eval must stay allowed:\n{text}"
    );
    assert!(
        !text.contains("pub use"),
        "a plain re-export is not itself a call:\n{text}"
    );
}

#[test]
fn a_plain_reexport_of_print_value_is_not_a_violation() {
    let source = r#"
        pub use crate::emacs_core::print::print_value;
        pub use crate::emacs_core::print::diagnostic_repr;
    "#;
    let violations = scan_source("reexport.rs", source);
    assert!(
        violations.is_empty(),
        "plain re-exports stay legal:\n{}",
        violations.join("\n")
    );
}

/// The parent `command_value_for_log` called `print_value`. The body is inlined
/// so a shallow CI checkout still compiles the row. `capture_command_loop_diagnostic`
/// is not an audited printer function, and this fixture shows it does not hide
/// the helper.
#[test]
fn reverting_command_loop_reports_print_value() {
    let source = r#"
        fn capture_command_loop_diagnostic(value: &Value) -> String {
            diagnostic_repr(value).to_string()
        }
        fn command_value_for_log(value: Value) -> String {
            value
                .as_bare_symbol_name()
                .map(str::to_owned)
                .unwrap_or_else(|| crate::emacs_core::print::print_value(&value))
        }
    "#;
    let violations = scan_source(
        "crates/neovm-core/src/emacs_core/commands/keyboard/command_loop.rs",
        source,
    );
    let text = violations.join("\n");
    assert!(
        text.contains("print_value"),
        "the parent command loop must report print_value:\n{text}"
    );
    assert!(
        text.contains("command_value_for_log"),
        "capture_command_loop_diagnostic must not hide command_value_for_log:\n{text}"
    );
    assert!(
        !text.contains("capture_command_loop_diagnostic"),
        "the bounded capture is not a printer call:\n{text}"
    );
}

/// The ten shapes a name denylist missed. Each one is a constructor of Lisp
/// text, including inside an audited function, an allowlisted module, and a
/// raw identifier.
#[test]
fn the_scan_rejects_the_missed_printer_shapes() {
    let raw = scan_source(
        "fixture.rs",
        r#"
            fn raw_ident(value: &Value) {
                r#print_value(&value);
            }
        "#,
    )
    .join("\n");
    assert!(
        raw.contains("print_value") && raw.contains("raw_ident"),
        "a raw identifier must be reported:\n{raw}"
    );

    let builtins = scan_source(
        "fixture.rs",
        r#"
            fn error_string(ctx: &mut Context, data: Value) {
                print::builtin_error_message_string(ctx, vec![data]);
            }
            fn bytes(ctx: &Context, value: &Value) {
                print::format_value_bytes_in_state_with_options(ctx, value);
            }
            fn prin(ctx: &mut Context, value: Value) {
                builtins::builtin_prin1_to_string(ctx, vec![value]);
            }
            fn formatted(ctx: &mut Context, value: Value) {
                strings::builtin_format_message(ctx, &[Value::string("%S"), value]);
            }
        "#,
    )
    .join("\n");
    assert!(
        builtins.contains("builtin_error_message_string"),
        "{builtins}"
    );
    assert!(
        builtins.contains("format_value_bytes_in_state_with_options"),
        "{builtins}"
    );
    assert!(builtins.contains("builtin_prin1_to_string"), "{builtins}");
    assert!(builtins.contains("builtin_format_message"), "{builtins}");

    let audited_log = scan_source(
        "commands/keyboard/command_loop.rs",
        r#"
            fn recursive_edit(value: &Value) {
                tracing::error!("{}", print_value(value));
            }
        "#,
    )
    .join("\n");
    assert!(
        audited_log.contains("print_value") && audited_log.contains("recursive_edit"),
        "an audited function must still report a tracing printer:\n{audited_log}"
    );

    let debug_format = scan_source(
        "runtime/debug/mod.rs",
        r#"
            fn format(value: &Value) -> String {
                print_value(value)
            }
        "#,
    )
    .join("\n");
    assert!(
        debug_format.contains("print_value") && debug_format.contains("`format`"),
        "Backtrace::format is not an audited printer:\n{debug_format}"
    );

    let allowlisted_log = scan_source(
        "crates/neovm-eval/src/emacs_core/lisp/print/mod.rs",
        r#"
            fn inside_printer(value: &Value) {
                tracing::error!("{}", print_value(value));
            }
        "#,
    )
    .join("\n");
    assert!(
        allowlisted_log.contains("print_value"),
        "a log macro in a printer module must be reported:\n{allowlisted_log}"
    );

    let wrapper = scan_source(
        "crates/neovm-eval/src/emacs_core/lisp/print/mod.rs",
        r#"
            pub fn lisp_text(value: &Value) -> String {
                print_value(value).into_lisp_text()
            }
            fn use_lisp_text(value: &Value) {
                lisp_text(value);
            }
        "#,
    )
    .join("\n");
    assert!(
        wrapper.contains("neutral printer wrapper `lisp_text`"),
        "a neutral public wrapper in the printer module must be reported:\n{wrapper}"
    );
    assert!(
        wrapper.contains("use_lisp_text"),
        "a same-file caller of that wrapper must be reported:\n{wrapper}"
    );

    let hoisted_sink = scan_source(
        "commands/keyboard/command_loop.rs",
        r#"
            fn recursive_edit(value: &Value) {
                let printed = print_value(value);
                tracing::error!("{}", printed.as_lisp_text());
            }
        "#,
    )
    .join("\n");
    assert!(
        hoisted_sink.contains("as_lisp_text") && hoisted_sink.contains("recursive_edit"),
        "a hoisted LispPrinted sink inside an audited function's log macro must be reported:\n{hoisted_sink}"
    );

    let external_sink = scan_source(
        "fixture.rs",
        r#"
            fn unwraps_neutral(value: &Value) -> String {
                neutral_printed(value).into_lisp_text()
            }
        "#,
    )
    .join("\n");
    assert!(
        external_sink.contains("into_lisp_text") && external_sink.contains("unwraps_neutral"),
        "unwrapping LispPrinted outside an audited site must be reported even for a neutral producer:\n{external_sink}"
    );

    // A local fed by an extractor and logged later (the hoisting shape).
    let hoisted_local = scan_source(
        "commands/keyboard/command_loop.rs",
        r#"
            fn recursive_edit(value: &Value) {
                let text = print_value(value).into_lisp_text();
                tracing::error!("{text}");
            }
        "#,
    )
    .join("\n");
    assert!(
        hoisted_local.contains("logs hoisted printer text `text`"),
        "a local hoisted from the printer and logged must be reported:\n{hoisted_local}"
    );

    // Bare-imported log macros and eprint!, inside an audited function.
    let bare_log = scan_source(
        "commands/keyboard/command_loop.rs",
        r#"
            use tracing::error;
            fn recursive_edit(value: &Value) {
                error!("{}", print_value(value).as_lisp_text());
                eprint!("{}", print_value(value));
            }
        "#,
    )
    .join("\n");
    assert!(
        bare_log.contains("print_value") && bare_log.contains("as_lisp_text"),
        "bare-imported error! and eprint! must be treated as log macros:\n{bare_log}"
    );

    // builtin_format/_slice are the %S formatters behind message/format.
    let builtin_format = scan_source(
        "fixture.rs",
        r#"
            fn f(ctx: &mut Context, value: Value) {
                strings::builtin_format(ctx, &[Value::string("%S"), value]);
                strings::builtin_format_slice(ctx, &[Value::string("%S"), value]);
            }
        "#,
    )
    .join("\n");
    assert!(
        builtin_format.contains("builtin_format")
            && builtin_format.contains("builtin_format_slice"),
        "builtin_format/_slice must be forbidden printer names:\n{builtin_format}"
    );

    // A full printer with a diagnostic_ name is a wrapper, and its caller.
    let diagnostic_wrapper = scan_source(
        "crates/neovm-eval/src/emacs_core/lisp/print/mod.rs",
        r#"
            pub fn diagnostic_full(value: &Value) -> String {
                print_value(value).into_lisp_text()
            }
            fn caller(value: &Value) {
                diagnostic_full(value);
            }
        "#,
    )
    .join("\n");
    assert!(
        diagnostic_wrapper.contains("neutral printer wrapper `diagnostic_full`"),
        "a diagnostic_-named full printer must be reported:\n{diagnostic_wrapper}"
    );
    assert!(
        diagnostic_wrapper.contains("calls neutral printer wrapper diagnostic_full"),
        "the caller of a diagnostic_ wrapper must be reported:\n{diagnostic_wrapper}"
    );

    // A trait impl method in a printer module (no `pub`).
    let trait_method = scan_source(
        "crates/neovm-eval/src/emacs_core/lisp/print/mod.rs",
        r#"
            trait Render { fn render(&self) -> String; }
            impl Render for Value {
                fn render(&self) -> String {
                    print_value(self).into_lisp_text()
                }
            }
            fn caller(value: &Value) {
                let _ = value.render();
            }
        "#,
    )
    .join("\n");
    assert!(
        trait_method.contains("neutral printer wrapper `render`"),
        "a trait impl method in a printer module must be reported:\n{trait_method}"
    );

    // macro_rules! body in a printer module expands an extractor at call sites.
    let printer_macro = scan_source(
        "crates/neovm-eval/src/emacs_core/lisp/print/mod.rs",
        r#"
            #[macro_export]
            macro_rules! printed {
                ($value:expr) => { print_value($value).into_lisp_text() };
            }
        "#,
    )
    .join("\n");
    assert!(
        printer_macro.contains("macro_rules body"),
        "an extracted printer macro body must be reported:\n{printer_macro}"
    );

    // write! into a String, then logged.
    let write_then_log = scan_source(
        "commands/keyboard/command_loop.rs",
        r#"
            fn recursive_edit(value: &Value) {
                let mut text = String::new();
                write!(text, "{}", print_value(value));
                tracing::error!("{text}");
            }
        "#,
    )
    .join("\n");
    assert!(
        write_then_log.contains("logs hoisted printer text `text`"),
        "write! into a local then logging it must be reported:\n{write_then_log}"
    );

    let format_for_log = scan_source(
        "crates/neovm-eval/src/emacs_core/lisp/print/mod.rs",
        r#"
            pub fn format_for_log(value: &Value) -> String {
                print_value(value).into_lisp_text()
            }
            fn caller(value: &Value) {
                format_for_log(value);
            }
        "#,
    )
    .join("\n");
    assert!(
        format_for_log.contains("neutral printer wrapper `format_for_log`"),
        "the scan rejects a format_ name that is not an explicit printer surface:\n{format_for_log}"
    );
    assert!(
        format_for_log.contains("calls neutral printer wrapper format_for_log"),
        "the scan rejects a caller of format_for_log:\n{format_for_log}"
    );

    let private_helper = scan_source(
        "crates/neovm-eval/src/emacs_core/lisp/print/mod.rs",
        r#"
            fn format_private(value: &Value) -> String {
                print_value(value).into_lisp_text()
            }
            pub fn diagnostic_extra(value: &Value) -> String {
                format_private(value)
            }
            fn caller(value: &Value) {
                diagnostic_extra(value);
            }
        "#,
    )
    .join("\n");
    assert!(
        private_helper.contains("neutral printer wrapper `diagnostic_extra`"),
        "the scan rejects a public function whose only printer call is a private helper:\n{private_helper}"
    );
    assert!(
        private_helper.contains("calls neutral printer wrapper diagnostic_extra"),
        "the scan rejects a caller of that private-helper wrapper:\n{private_helper}"
    );

    let bytes = scan_source(
        "fixture.rs",
        r#"
            fn leak(value: &Value) {
                let text = print_value(value).into_lisp_bytes();
                tracing::error!("{}", String::from_utf8_lossy(&text));
            }
        "#,
    )
    .join("\n");
    assert!(
        bytes.contains("into_lisp_bytes"),
        "the scan rejects into_lisp_bytes:\n{bytes}"
    );

    let protocol = scan_source(
        "fixture.rs",
        r#"
            fn leak(value: &Value) {
                let text = print_value(value).into_protocol_string();
                tracing::error!("{text}");
            }
        "#,
    )
    .join("\n");
    assert!(
        protocol.contains("into_protocol_string"),
        "the scan rejects into_protocol_string outside an audited function:\n{protocol}"
    );

    let write_to_sink = scan_source(
        "commands/keyboard/command_loop.rs",
        r#"
            fn recursive_edit(value: &Value) {
                let mut buffer = Vec::new();
                print_value(value).write_to(&mut buffer);
                tracing::error!("{}", String::from_utf8_lossy(&buffer));
            }
        "#,
    )
    .join("\n");
    assert!(
        write_to_sink.contains("write_to")
            && write_to_sink.contains("logs hoisted printer text `buffer`"),
        "the scan rejects write_to of printer text into a logged buffer:\n{write_to_sink}"
    );

    let assigned = scan_source(
        "fixture.rs",
        r#"
            fn leak(value: &Value) {
                let mut text = String::new();
                text = print_value(value).into_lisp_text();
                tracing::error!("{text}");
            }
        "#,
    )
    .join("\n");
    assert!(
        assigned.contains("logs hoisted printer text `text`"),
        "the scan rejects an assignment of printer text:\n{assigned}"
    );

    let pushed = scan_source(
        "fixture.rs",
        r#"
            fn leak(value: &Value) {
                let mut text = String::new();
                text.push_str(print_value(value).as_lisp_text());
                tracing::error!("{text}");
            }
        "#,
    )
    .join("\n");
    assert!(
        pushed.contains("logs hoisted printer text `text`"),
        "the scan rejects push_str of printer text:\n{pushed}"
    );

    let extended = scan_source(
        "fixture.rs",
        r#"
            fn leak(value: &Value) {
                let mut text = String::new();
                text.extend(print_value(value).as_lisp_text().chars());
                tracing::error!("{text}");
            }
        "#,
    )
    .join("\n");
    assert!(
        extended.contains("logs hoisted printer text `text`"),
        "the scan rejects extend of printer text:\n{extended}"
    );

    let message_primitives = scan_source(
        "fixture.rs",
        r#"
            fn leak(ctx: &mut Context, value: Value) {
                builtin_message(ctx, &[Value::string("%S"), value]);
                builtin_princ(ctx, vec![value]);
                builtin_print(ctx, vec![value]);
            }
        "#,
    )
    .join("\n");
    assert!(
        message_primitives.contains("builtin_message")
            && message_primitives.contains("builtin_princ")
            && message_primitives.contains("builtin_print"),
        "the scan rejects builtin_message, builtin_princ, and builtin_print:\n{message_primitives}"
    );

    let producer = scan_source(
        "fixture.rs",
        r#"
            fn leak(name: &str, value: &Value) {
                let text = describe_function(name, value, None);
                tracing::error!("{text}");
            }
        "#,
    )
    .join("\n");
    assert!(
        producer.contains("describe_function"),
        "the scan rejects a logged describe_function result:\n{producer}"
    );
}
