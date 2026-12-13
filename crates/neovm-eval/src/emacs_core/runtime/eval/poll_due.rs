//! Evaluator side of [`neovm_value::poll_due::PollDue`].
//!
//! The token is the peer's `neovm-value` file (`989fca0be6`): one poll API,
//! with the carried value visible to the poller. This module is the atom
//! lookup's pure-span producer and `Context`'s [`QuitPoll`] implementation.
//! A quit poll dispatches before it returns, so the hook runs while the
//! bindings at the poll are still in force.

use std::num::NonZeroU32;

use neovm_value::error::{EvalResult, Flow};
use neovm_value::intern::SymId;
use neovm_value::poll_due::{PollDue, PureSpan, PureSpanProof, QuitPoll};

use super::{Context, SpecBinding};

/// A flow `dispatch_signal` has already searched.
///
/// The type is public because [`QuitPoll::quit_poll`] is. The field is
/// private to this module, so only [`Context::poll_quit_dispatching`] (and
/// the root-pop arm below, which dispatches before it wraps) can build one.
/// A formal binder cannot hand the unsearched `maybe_quit` flow back as if
/// it had been dispatched.
pub struct DispatchedFlow(Flow);

impl DispatchedFlow {
    pub(crate) fn into_flow(self) -> Flow {
        self.0
    }
}

impl QuitPoll<EvalResult> for Context {
    type Flow = DispatchedFlow;

    #[inline(always)]
    fn quit_poll(&mut self, live: &EvalResult) -> Result<(), DispatchedFlow> {
        // Tail walks and owners still resolve through [`PollDue::resume`]:
        // their carried value is the walk state, which a continued quit does
        // not invalidate. Symbol lookup uses [`Context::observe_symbol_quit`]
        // so a continue cannot be paired with a value read before the poll.
        if self.maybe_quit_hot_ok() {
            return Ok(());
        }
        self.quit_poll_rooted(live)
    }
}

/// One observation of quit against a symbol binding.
///
/// [`QuitObservation::NoQuit`] carries the binding read after the same flag
/// load that saw no quit. [`QuitObservation::Continued`] carries nothing: the
/// debugger may have stored a new value, and the caller re-reads.
/// [`QuitObservation::Propagate`] is an already-searched quit.
pub(crate) enum QuitObservation {
    NoQuit(EvalResult),
    Continued,
    Propagate(DispatchedFlow),
}

#[cfg(test)]
thread_local! {
    static QUIT_OBSERVATION_INJECT: std::cell::Cell<Option<SymId>> =
        const { std::cell::Cell::new(None) };
}

/// Test seam. The next observation of `sym` sets `quit-flag` before the one
/// flag load, which is the point a signal would otherwise arrive between a
/// caller's earlier `maybe_quit_hot_ok` and this poll.
#[cfg(test)]
pub(crate) fn arm_quit_flag_at_symbol_observation(sym: SymId) {
    QUIT_OBSERVATION_INJECT.with(|cell| cell.set(Some(sym)));
}

/// The quit-flag write lives in this `#[cfg(test)]` item. The production
/// writer scan skips test items, and `observe_symbol_quit` must not call
/// `set_quit_flag_value` itself.
#[cfg(test)]
fn apply_quit_observation_inject(ctx: &mut Context, reread: SymId) {
    if QUIT_OBSERVATION_INJECT.with(|cell| cell.get() == Some(reread)) {
        QUIT_OBSERVATION_INJECT.with(|cell| cell.set(None));
        ctx.set_quit_flag_value(neovm_value::value::Value::T);
    }
}

#[cfg(not(test))]
fn apply_quit_observation_inject(_ctx: &mut Context, _reread: SymId) {}

impl Context {
    /// Sample quit once, then either read `reread` or dispatch.
    ///
    /// The caller's earlier hot check is not an input. A quit that arrives
    /// at this function is the quit this observation handles, and a continue
    /// returns [`QuitObservation::Continued`] with no value attached.
    #[inline(always)]
    pub(crate) fn observe_symbol_quit(
        &mut self,
        reread: SymId,
        live: &EvalResult,
    ) -> QuitObservation {
        apply_quit_observation_inject(self, reread);
        if self.maybe_quit_hot_ok() {
            return QuitObservation::NoQuit(self.read_symbol_binding(reread));
        }
        match self.quit_poll_rooted(live) {
            Ok(()) => QuitObservation::Continued,
            Err(flow) => QuitObservation::Propagate(flow),
        }
    }
}

impl Context {
    /// Root an `Ok` value across the slow poll.
    ///
    /// GNU reads the binding after `Fassq` returns (`src/eval.c:2592-2594`).
    /// This root keeps an `Ok` value a real Lisp object while the debugger
    /// runs (`src/eval.c:2055-2060`). It is not the answer:
    /// [`Context::observe_symbol_quit`] reads after the flag load, and a
    /// continue makes the caller read again. An `Err` is already pinned by
    /// flow creation.
    #[cold]
    #[inline(never)]
    fn quit_poll_rooted(&mut self, live: &EvalResult) -> Result<(), DispatchedFlow> {
        let Ok(value) = live else {
            return self.poll_quit_dispatching();
        };
        let base = self.specpdl.len();
        let rooted = *value;
        self.push_specpdl_with(|| SpecBinding::GcRoot { value: rooted });
        let polled = self.poll_quit_dispatching();
        if let Err(flow) = self.unbind_to_result(base) {
            return match self.dispatch_signal_flow_cold(flow) {
                Ok(_) => polled,
                Err(flow) => Err(DispatchedFlow(flow)),
            };
        }
        polled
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
    pub(crate) fn poll_quit_dispatching(&mut self) -> Result<(), DispatchedFlow> {
        match self
            .maybe_quit(&crate::emacs_core::eval::RootedScope::current())
            .and_then(crate::emacs_core::eval::QuitOutcome::into_result)
        {
            Ok(()) => Ok(()),
            Err(flow) => match self.dispatch_signal_flow_cold(flow) {
                Ok(_) => Ok(()),
                Err(flow) => Err(DispatchedFlow(flow)),
            },
        }
    }
}

/// Atom-lookup answer. [`Self::Ready`] crossed no quit point. [`Self::Due`]
/// is the pure-span token the caller resumes after publishing roots.
/// `reread` is the symbol whose binding a slow poll must read again.
pub(crate) enum AfterPureLookup<T> {
    Ready(T),
    Due {
        due: PollDue<T, PureSpan>,
        reread: SymId,
    },
}

impl<T> AfterPureLookup<T> {
    /// Producer: the atom lookup (`eval_symbol_with_quit` and
    /// `try_eval_atom_undispatched`). `polls == 0` stays [`Self::Ready`]
    /// and ignores `reread`.
    ///
    /// The span is the Fassq replay: no Lisp, no store. [`PureSpanProof::mint`]
    /// is the feature-gated constructor. This function is its only caller.
    #[inline(always)]
    pub(crate) fn from_atom_lookup(next: T, polls: u8, reread: SymId) -> Self {
        match NonZeroU32::new(u32::from(polls)) {
            Some(due) => Self::Due {
                due: PollDue::pure_span(next, due, PureSpanProof::mint()),
                reread,
            },
            None => Self::Ready(next),
        }
    }
}

impl AfterPureLookup<EvalResult> {
    /// The caller has published every root the slow path must keep. Quit
    /// during the replay preempts the looked-up value, including a
    /// void-variable error. The quit is dispatched at the poll. The `Err`
    /// arm does not dispatch again: [`DispatchedFlow`] is already searched.
    ///
    /// Each poll is one [`QuitObservation`]. `NoQuit` carries the binding
    /// read after that flag load. `Continued` carries nothing, and the
    /// caller reads again. The Fassq count is not replayed
    /// (`src/eval.c:2592-2594`).
    #[inline(always)]
    pub(crate) fn finish_after_roots(self, ctx: &mut Context) -> EvalResult {
        match self {
            Self::Ready(Ok(value)) => Ok(value),
            Self::Ready(Err(flow)) => ctx.dispatch_signal_flow_cold(flow),
            Self::Due { due, reread } => {
                // Each poll is one observation. `NoQuit` is a binding read
                // under that observation. `Continued` drops every earlier
                // read; the caller re-reads after the debugger returns.
                let mut carried: Option<EvalResult> = None;
                let mut left = due.due().get();
                loop {
                    match ctx.observe_symbol_quit(reread, due.live()) {
                        QuitObservation::Propagate(flow) => return Err(flow.into_flow()),
                        QuitObservation::Continued => carried = None,
                        QuitObservation::NoQuit(value) => carried = Some(value),
                    }
                    left -= 1;
                    if left == 0 {
                        break;
                    }
                }
                let result = match carried {
                    Some(value) => value,
                    None => ctx.read_symbol_binding(reread),
                };
                ctx.dispatch_signal_result_if_needed(result)
            }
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
        matches!(
            name,
            "pure_span" | "after_pure_span" | "each_point" | "mint"
        )
    }

    #[derive(Default)]
    struct ProducerScan {
        function: Vec<String>,
        impl_self: Vec<String>,
        producers: Vec<String>,
        preempts: Vec<String>,
        /// Functions that call the undispatched `maybe_quit`.
        undispatched_callers: Vec<String>,
        /// Those calls that sit in a poll site, which must dispatch instead.
        undispatched_at_poll: Vec<String>,
        in_poll_site: bool,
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

        fn note_undispatched(&mut self, name: &str) {
            if name != "maybe_quit" {
                return;
            }
            let here = self.here();
            self.undispatched_callers.push(here.clone());
            if self.in_poll_site {
                self.undispatched_at_poll.push(here);
            }
        }

        fn enter_fn(
            &mut self,
            name: &str,
            _attrs: &[syn::Attribute],
            visit: impl FnOnce(&mut Self),
        ) {
            let poll_site = name == "quit_poll"
                || (name == "maybe_quit"
                    && self.impl_self.last().is_some_and(|ty| {
                        ty == "DynamicFormalBindings" || ty == "LexicalFormalBindings"
                    }));
            let saved = self.in_poll_site;
            if poll_site {
                self.in_poll_site = true;
            }
            self.function.push(name.to_owned());
            visit(self);
            self.function.pop();
            self.in_poll_site = saved;
        }
    }

    fn type_ident(ty: &syn::Type) -> String {
        match ty {
            syn::Type::Path(path) => path
                .path
                .segments
                .last()
                .map(|segment| segment.ident.to_string())
                .unwrap_or_default(),
            syn::Type::Reference(reference) => type_ident(&reference.elem),
            _ => String::new(),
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
            self.enter_fn(&item.sig.ident.to_string(), &item.attrs, |this| {
                visit::visit_item_fn(this, item);
            });
        }

        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            if test_only(&item.attrs) {
                return;
            }
            self.enter_fn(&item.sig.ident.to_string(), &item.attrs, |this| {
                visit::visit_impl_item_fn(this, item);
            });
        }

        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            if test_only(&item.attrs) {
                return;
            }
            self.impl_self.push(type_ident(&item.self_ty));
            visit::visit_item_impl(self, item);
            self.impl_self.pop();
        }

        fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
            if let Some(last) = expr.path.segments.last() {
                let name = last.ident.to_string();
                self.note_constructor(&name);
                // `PollDue::preempt(d, q)` is a function path, not a method.
                if name == "preempt" {
                    self.preempts.push(self.here());
                }
                self.note_undispatched(&name);
            }
            visit::visit_expr_path(self, expr);
        }

        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            let method = call.method.to_string();
            self.note_constructor(&method);
            if method == "preempt" {
                self.preempts.push(self.here());
            }
            self.note_undispatched(&method);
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
            if text.contains("pure_span") || text.contains("each_point") || text.contains("::mint")
            {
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

    #[test]
    fn poll_due_producer_guard_rejects_ufcs_preempt() {
        let mut files = candidate_sources();
        let entry = files
            .iter_mut()
            .find(|(crate_dir, relative, _)| {
                crate_dir == "neovm-eval" && relative == "emacs_core/runtime/eval/poll_due.rs"
            })
            .expect("poll_due.rs is a candidate");
        entry.2.push_str(
            "\nfn probe_ufcs(d: u8, q: &mut u8) {\n    \
             let _ = neovm_value::poll_due::PollDue::preempt(d, q);\n}\n",
        );
        let (found, _) = violations(&files);
        assert!(
            found.iter().any(|line| line.contains("probe_ufcs")),
            "UFCS preempt was not caught: {found:?}"
        );
    }

    fn poll_site_sources() -> Vec<(String, String, String)> {
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root");
        [
            "emacs_core/runtime/eval/apply.rs",
            "emacs_core/runtime/eval/poll_due.rs",
        ]
        .into_iter()
        .map(|relative| {
            let path = workspace.join("crates/neovm-eval/src").join(relative);
            let text = std::fs::read_to_string(&path).unwrap();
            ("neovm-eval".to_owned(), relative.to_owned(), text)
        })
        .collect()
    }

    fn scan_poll_sites(files: &[(String, String, String)]) -> (Vec<String>, Vec<String>) {
        let mut at_poll = Vec::new();
        let mut callers = Vec::new();
        for (crate_dir, relative, source) in files {
            let Ok(ast) = syn::parse_file(source) else {
                at_poll.push(format!("{crate_dir}/src/{relative} did not parse"));
                continue;
            };
            let mut scan = ProducerScan::default();
            scan.visit_file(&ast);
            for function in scan.undispatched_at_poll {
                at_poll.push(format!(
                    "{crate_dir}/src/{relative}: `{function}` calls maybe_quit"
                ));
            }
            for function in scan.undispatched_callers {
                callers.push(format!("{crate_dir}/{relative}::{function}"));
            }
        }
        (at_poll, callers)
    }

    #[test]
    fn poll_sites_dispatch_instead_of_maybe_quit() {
        let (at_poll, callers) = scan_poll_sites(&poll_site_sources());
        assert!(at_poll.is_empty(), "{at_poll:#?}");
        assert!(
            callers
                .iter()
                .any(|site| site.ends_with("::poll_quit_dispatching")),
            "poll_quit_dispatching no longer calls maybe_quit: {callers:?}"
        );
    }

    #[test]
    fn poll_site_guard_rejects_an_undispatched_formal_poll() {
        let mut files = poll_site_sources();
        let apply = files
            .iter_mut()
            .find(|(_, relative, _)| relative.ends_with("apply.rs"))
            .expect("apply.rs");
        apply.2.push_str(
            "\nimpl DynamicFormalBindings<'static> {\n    \
             fn maybe_quit(&mut self) -> u8 {\n        \
             self.context.maybe_quit();\n        \
             0\n    }\n}\n",
        );
        let (at_poll, _) = scan_poll_sites(&files);
        assert!(
            at_poll.iter().any(|line| line.contains("maybe_quit")),
            "undispatched formal poll was not caught: {at_poll:?}"
        );
    }

    /// `pure-span-mint` is the evaluator's mint. Cargo unifies features, so
    /// the guard on call sites is what stops every other crate. This check
    /// stops another manifest from turning the mint on.
    #[test]
    fn pure_span_mint_feature_is_enabled_only_by_neovm_eval() {
        let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|path| path.parent())
            .expect("workspace root");
        let crates = workspace.join("crates");
        let mut offenders = Vec::new();
        for entry in std::fs::read_dir(&crates).unwrap() {
            let entry = entry.unwrap();
            let manifest = entry.path().join("Cargo.toml");
            if !manifest.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&manifest).unwrap();
            if !text.contains("pure-span-mint") {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name != "neovm-value" && name != "neovm-eval" {
                offenders.push(name.into_owned());
            }
        }
        assert!(
            offenders.is_empty(),
            "only neovm-eval may enable pure-span-mint: {offenders:?}"
        );
    }
}
