//! Evaluator side of [`neovm_value::poll_due::PollDue`].
//!
//! The token is the peer's `neovm-value` file (`989fca0be6`): one poll API,
//! with the carried value visible to the poller. This module is the atom
//! lookup's pure-span producer and `Context`'s [`QuitPoll`] implementation.
//! A quit poll dispatches before it returns, so the hook runs while the
//! bindings at the poll are still in force.

use std::num::NonZeroU32;

use neovm_value::error::{EvalResult, Flow};
use neovm_value::poll_due::{PollDue, PureSpan, PureSpanProof, QuitPoll};

use super::Context;

impl QuitPoll<EvalResult> for Context {
    type Flow = Flow;

    #[inline(always)]
    fn quit_poll(&mut self, live: &EvalResult) -> Result<(), Flow> {
        // Callers publish the lexenv and the symbol cell before `resume`.
        // Those cells are the moving-GC roots. `live` is here so the poller
        // can see the value; copying it would not receive a writeback.
        let _live = live;
        self.poll_quit_dispatching()
    }
}

impl Context {
    /// One quit poll. The returned flow has already been dispatched.
    ///
    /// `maybe_quit` builds a signal that has not been searched. Dispatching
    /// it here runs `signal-hook-function` and the debugger while the
    /// caller's dynamic bindings are still on the stack. A later boundary
    /// sees `search_complete` and does not search again.
    #[inline(always)]
    pub(crate) fn poll_quit_dispatching(&mut self) -> Result<(), Flow> {
        match self.maybe_quit() {
            Ok(()) => Ok(()),
            Err(flow) => match self.dispatch_signal_flow_cold(flow) {
                Ok(_) => Ok(()),
                Err(flow) => Err(flow),
            },
        }
    }
}

/// Atom-lookup answer. [`Self::Ready`] crossed no quit point. [`Self::Due`]
/// is the pure-span token the caller resumes after publishing roots.
pub(crate) enum AfterPureLookup<T> {
    Ready(T),
    Due(PollDue<T, PureSpan>),
}

impl<T> AfterPureLookup<T> {
    /// Producer: the atom lookup (`eval_symbol_with_quit` and
    /// `try_eval_atom_undispatched`). `polls == 0` stays [`Self::Ready`].
    ///
    /// The span is the Fassq replay: no Lisp, no store. [`PureSpanProof`]
    /// is that statement, and it is the only way to mint the token.
    #[inline(always)]
    pub(crate) fn from_atom_lookup(next: T, polls: u8) -> Self {
        match NonZeroU32::new(u32::from(polls)) {
            Some(due) => Self::Due(PollDue::pure_span(
                next,
                due,
                PureSpanProof::span_ran_no_lisp_and_stored_nothing(),
            )),
            None => Self::Ready(next),
        }
    }
}

impl AfterPureLookup<EvalResult> {
    /// The caller has published every root the slow path must keep. Quit
    /// during the replay preempts the looked-up value, including a
    /// void-variable error. The quit is dispatched at the poll, and again
    /// here if a caller handed back a flow the poll had not searched.
    #[inline(always)]
    pub(crate) fn finish_after_roots(self, ctx: &mut Context) -> EvalResult {
        match self {
            Self::Ready(Ok(value)) => Ok(value),
            Self::Ready(Err(flow)) => ctx.dispatch_signal_flow_cold(flow),
            Self::Due(due) => match due.resume(ctx) {
                Ok(result) => ctx.dispatch_signal_result_if_needed(result),
                Err(flow) => ctx.dispatch_signal_flow_cold(flow),
            },
        }
    }
}

/// `(crate, path under src, function)` allowed to mint a [`PollDue`].
/// `each_point` has no producer until the tail walk lands on this branch.
const POLL_DUE_PRODUCERS: &[(&str, &str, &str)] = &[(
    "neovm-eval",
    "emacs_core/runtime/eval/poll_due.rs",
    "from_atom_lookup",
)];

#[cfg(test)]
mod tests {
    use super::*;

    use syn::visit::{self, Visit};

    fn constructor_name(name: &str) -> bool {
        matches!(name, "pure_span" | "each_point")
    }

    #[derive(Default)]
    struct ProducerScan {
        function: Vec<String>,
        producers: Vec<String>,
        preempts: Vec<String>,
    }

    impl ProducerScan {
        fn here(&self) -> String {
            self.function
                .last()
                .cloned()
                .unwrap_or_else(|| "<module>".to_owned())
        }

        fn note_constructor(&mut self, name: &str) {
            if constructor_name(name) {
                let here = self.here();
                self.producers.push(here);
            }
        }
    }

    fn cfg_is_test(meta: &syn::Meta) -> bool {
        match meta {
            syn::Meta::Path(path) => path.is_ident("test"),
            syn::Meta::List(list) => list.path.is_ident("all")
                && list
                    .parse_args_with(
                        syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                    )
                    .is_ok_and(|predicates| predicates.iter().any(cfg_is_test)),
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

    impl<'ast> Visit<'ast> for ProducerScan {
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            if !test_only(&item.attrs) {
                visit::visit_item_mod(self, item);
            }
        }

        fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
            if test_only(&item.attrs) {
                return;
            }
            self.function.push(item.sig.ident.to_string());
            visit::visit_item_fn(self, item);
            self.function.pop();
        }

        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            if test_only(&item.attrs) {
                return;
            }
            self.function.push(item.sig.ident.to_string());
            visit::visit_impl_item_fn(self, item);
            self.function.pop();
        }

        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            if !test_only(&item.attrs) {
                visit::visit_item_impl(self, item);
            }
        }

        fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
            if let Some(last) = expr.path.segments.last() {
                self.note_constructor(&last.ident.to_string());
            }
            visit::visit_expr_path(self, expr);
        }

        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            let method = call.method.to_string();
            self.note_constructor(&method);
            if method == "preempt" {
                let here = self.here();
                self.preempts.push(here);
            }
            visit::visit_expr_method_call(self, call);
        }

        fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
            if !test_only(&item.attrs) {
                self.note_use(&item.tree);
            }
            visit::visit_item_use(self, item);
        }

        fn visit_macro(&mut self, mac: &'ast syn::Macro) {
            let text = mac.tokens.to_string();
            let here = self.here();
            if text.contains("pure_span") || text.contains("each_point") {
                self.producers.push(here.clone());
            }
            if text.contains("preempt") {
                self.preempts.push(here);
            }
            visit::visit_macro(self, mac);
        }
    }

    impl ProducerScan {
        fn note_use(&mut self, tree: &syn::UseTree) {
            match tree {
                syn::UseTree::Path(path) => self.note_use(&path.tree),
                syn::UseTree::Name(name) => self.note_constructor(&name.ident.to_string()),
                syn::UseTree::Rename(rename) => self.note_constructor(&rename.ident.to_string()),
                syn::UseTree::Group(group) => {
                    for item in &group.items {
                        self.note_use(item);
                    }
                }
                syn::UseTree::Glob(_) => {}
            }
        }
    }

    fn candidate_sources() -> Vec<(String, String, String)> {
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root");
        let mut out = Vec::new();
        for crate_dir in ["neovm-eval", "neovm-value"] {
            let src = workspace.join("crates").join(crate_dir).join("src");
            let mut stack = vec![src.clone()];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir).unwrap() {
                    let entry = entry.unwrap();
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                        continue;
                    }
                    let text = std::fs::read_to_string(&path).unwrap();
                    if !text.contains("poll_due")
                        && !text.contains("PollDue")
                        && !text.contains("pure_span")
                        && !text.contains("each_point")
                    {
                        continue;
                    }
                    let rel = path
                        .strip_prefix(&src)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.push((crate_dir.to_owned(), rel, text));
                }
            }
        }
        out
    }

    fn violations(files: &[(String, String, String)]) -> (Vec<String>, Vec<String>) {
        let mut found = Vec::new();
        let mut seen = Vec::new();
        for (crate_dir, relative, source) in files {
            if crate_dir == "neovm-value" && relative == "poll_due.rs" {
                continue;
            }
            let Ok(ast) = syn::parse_file(source) else {
                found.push(format!("{crate_dir}/src/{relative} did not parse"));
                continue;
            };
            if test_only(&ast.attrs) {
                continue;
            }
            let mut scan = ProducerScan::default();
            scan.visit_file(&ast);
            for function in scan.producers {
                let site = (crate_dir.as_str(), relative.as_str(), function.as_str());
                seen.push(format!("{crate_dir}/{relative}::{function}"));
                if !POLL_DUE_PRODUCERS.contains(&site) {
                    found.push(format!(
                        "{crate_dir}/src/{relative}: `{function}` mints a PollDue"
                    ));
                }
            }
            for function in scan.preempts {
                found.push(format!(
                    "{crate_dir}/src/{relative}: `{function}` calls preempt"
                ));
            }
        }
        (found, seen)
    }

    #[test]
    fn poll_due_producers_are_the_atom_lookup() {
        let (found, seen) = violations(&candidate_sources());
        assert!(found.is_empty(), "{found:#?}");
        for (crate_dir, file, function) in POLL_DUE_PRODUCERS {
            let key = format!("{crate_dir}/{file}::{function}");
            assert!(
                seen.iter().any(|site| site == &key),
                "listed producer {key} is gone: {seen:?}"
            );
        }
    }

    #[test]
    fn poll_due_producer_guard_rejects_a_renamed_constructor() {
        let mut files = candidate_sources();
        let entry = files
            .iter_mut()
            .find(|(crate_dir, relative, _)| {
                crate_dir == "neovm-eval" && relative == "emacs_core/runtime/eval/poll_due.rs"
            })
            .expect("poll_due.rs is a candidate");
        entry.2.push_str(
            "\nfn probe_due() {\n    \
             use neovm_value::poll_due::PollDue::each_point as make;\n    \
             let _ = make(1u8);\n}\n",
        );
        let (found, _) = violations(&files);
        assert!(
            found.iter().any(|line| line.contains("probe_due")),
            "renamed constructor was not caught: {found:?}"
        );
    }
}
