//! Evaluator side of [`neovm_value::poll_due::PollDue`].
//!
//! The token lives in `neovm-value` (lead #24498). This module is the atom
//! lookup's pure-span producer and `Context`'s [`QuitPoll`] implementation.
//! `resume` runs `maybe_quit` only after the caller has published roots.

use neovm_value::error::{EvalResult, Flow};
use neovm_value::poll_due::{PollDue, PureSpan, QuitPoll};

use super::Context;

impl QuitPoll for Context {
    type Error = Flow;

    #[inline(always)]
    fn poll_quit(&mut self) -> Result<(), Flow> {
        self.maybe_quit()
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
    #[inline(always)]
    pub(crate) fn from_atom_lookup(next: T, polls: u8) -> Self {
        match PollDue::from_pure_count(next, u32::from(polls)) {
            Ok(due) => Self::Due(due),
            Err(next) => Self::Ready(next),
        }
    }
}

impl AfterPureLookup<EvalResult> {
    /// The caller has published every root the slow path must keep. Quit
    /// during the replay preempts the looked-up value, including a
    /// void-variable error.
    #[inline(always)]
    pub(crate) fn finish_after_roots(self, ctx: &mut Context) -> EvalResult {
        match self {
            Self::Ready(Ok(value)) => Ok(value),
            Self::Ready(Err(flow)) => ctx.dispatch_signal_flow_cold(flow),
            Self::Due(due) => match due.resume(ctx) {
                Ok(result) => ctx.dispatch_signal_result_if_needed(result),
                Err(flow) => Err(flow),
            },
        }
    }
}

/// Files allowed to call the atom-lookup producer, plus the tail-step
/// producer named before its file exists.
pub(crate) const POLL_DUE_PRODUCERS: &[&str] = &[
    "emacs_core/runtime/eval/mod.rs",
    "emacs_core/runtime/eval/tree_walk.rs",
    "emacs_core/runtime/eval/poll_due.rs",
    "TailWalk::step",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_sources() -> Vec<(String, String)> {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emacs_core/runtime/eval");
        let mut out = Vec::new();
        let mut stack = vec![root];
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
                let rel = path
                    .strip_prefix(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"))
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, text));
            }
        }
        out
    }

    #[test]
    fn poll_due_producers_are_the_atom_lookup_and_tail_step() {
        let mut atom = Vec::new();
        let mut pure = Vec::new();
        let mut tail = Vec::new();
        let mut preempt = Vec::new();
        for (rel, text) in eval_sources() {
            // This file holds the needles, so it is not a call site.
            let adapter = rel.ends_with("eval/poll_due.rs");
            if !adapter && text.contains("AfterPureLookup::from_atom_lookup") {
                atom.push(rel.clone());
            }
            if text.contains("PollDue::from_pure_count") {
                pure.push(rel.clone());
            }
            if !adapter && text.contains("PollDue::from_tail_step") {
                tail.push(rel.clone());
            }
            if !adapter && text.contains(".preempt(") {
                preempt.push(rel);
            }
        }
        assert!(
            atom.iter()
                .all(|site| POLL_DUE_PRODUCERS.contains(&site.as_str())),
            "atom lookup producer called outside the allowlist: {atom:?}"
        );
        assert!(
            pure.iter().all(|site| site.ends_with("eval/poll_due.rs")),
            "from_pure_count is only the atom lookup's constructor: {pure:?}"
        );
        assert!(
            tail.iter().all(|site| site.contains("tail_walk")),
            "tail-step producer must live in TailWalk::step: {tail:?}"
        );
        assert!(
            preempt.iter().all(|site| site.contains("parallel_exec")),
            "preempt is the only maker of Preemption and is parallel_exec-only: {preempt:?}"
        );
        assert!(
            atom.iter().any(|site| site.ends_with("eval/mod.rs"))
                && atom.iter().any(|site| site.ends_with("eval/tree_walk.rs")),
            "the atom lookup must mint PollDue through from_atom_lookup: {atom:?}"
        );
    }
}
