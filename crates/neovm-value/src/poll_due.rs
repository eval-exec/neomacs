//! The evaluator's one poll token: [`PollDue`], "quit polls are due here".
//!
//! A computation that runs long without a byte-code back edge (a list walk,
//! an atom lookup) reaches points where GNU Emacs calls `maybe_quit`
//! (`src/lisp.h` `FOR_EACH_TAIL_INTERNAL`, `rarely_quit`; emacs-mirror
//! a360712c9d). The code that reaches such a point does not poll itself: it
//! hands its caller a [`PollDue`] holding the value it would go on with, and
//! the caller resolves the token in one of two ways.
//!
//! - **Main** (and any thread with a quit poller): [`PollDue::resume`] RUNS
//!   the due polls through a [`QuitPoll`] (the evaluator's `Context` runs
//!   `maybe_quit`; a caller without a `Context` runs the leaf poller), then
//!   yields the value. A token cannot be resolved without running them, and
//!   `#[must_use]` keeps it from being dropped silently.
//! - **A parallel owner**: [`PollDue::preempt`] polls the owner's edge
//!   through the same trait. A pending stop or interrupt ends the
//!   computation with a [`Preemption`] (this is its only maker), which
//!   carries the edge's cause and nothing the computation read: the owner
//!   parks and restarts the computation from its operands.
//!
//! # Order
//!
//! The polls run BEFORE whatever the producer left pending in the value:
//! GNU's `FOR_EACH_TAIL_STEP_CYCLEP` calls `maybe_quit` before that step's
//! cycle compare, so a walk's token carries the pending compare and the
//! caller makes it after resolving (`tail_walk::TailWalk::settle`). With
//! `quit-flag` set, `length` of a circular list quits rather than signalling
//! `circular-list` whenever the quit point comes first.
//!
//! # Spans
//!
//! `S` says how many polls one token may batch:
//!
//! - [`EachPoint`]: exactly one, at the point GNU polls. Its only
//!   constructor, [`PollDue::each_point`], sets `due == 1`.
//! - [`PureSpan`]: `due >= 1` polls deferred to the end of a span that ran
//!   no Lisp and had no side effect a quit could have interrupted, so
//!   running them together at its end is unobservable. Its constructor,
//!   [`PollDue::pure_span`], takes the [`PureSpanProof`] the producer names.
//!   The proof's cross-crate mint is [`PureSpanProof::mint`], and only the
//!   `pure-span-mint` feature exposes it. `neovm-eval` is the one crate
//!   that enables that feature.
//!
//! [`PollDue::resume`] debug-asserts the rule.
//!
//! The producers are listed in the architecture guard
//! (`poll_due_producer_guard_test`): `tail_walk::TailWalk` and the
//! evaluator's atom lookup. This file has no dependency, so the Loom model
//! `crates/neovm-core/tests/pure-walk-loom` compiles it as it ships.
#![forbid(unsafe_code)]

/// Run one quit poll, with LIVE (the value the producer goes on with) still
/// reachable: a poll's slow path can run Lisp, so a caller that roots values
/// roots what LIVE holds across it.
pub trait QuitPoll<T: ?Sized> {
    /// What a poll that does not return ends with: a signal (`quit`, a
    /// `thread-signal`) for Main, the edge's cause for an owner.
    type Flow;

    /// One poll at a quit point.
    fn quit_poll(&mut self, live: &T) -> Result<(), Self::Flow>;
}

/// How many polls one [`PollDue`] may batch (sealed).
pub trait PollSpan: sealed::Sealed {
    /// Whether a token of this span may carry more than one poll.
    const BATCHES: bool;
}

/// One poll, at the point GNU polls (`due == 1` by construction).
#[derive(Debug)]
pub enum EachPoint {}

/// Polls deferred to the end of a span with no Lisp and no side effect
/// (`due >= 1`, [`PureSpanProof`]).
#[derive(Debug)]
pub enum PureSpan {}

impl PollSpan for EachPoint {
    const BATCHES: bool = false;
}

impl PollSpan for PureSpan {
    const BATCHES: bool = true;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::EachPoint {}
    impl Sealed for super::PureSpan {}

    /// The only mint of a [`super::PureSpanProof`]. The module is private, so
    /// another crate cannot name this path. `pub(crate)` keeps
    /// [`super::PureSpanProof::span_ran_no_lisp_and_stored_nothing`] inside
    /// neovm-value. The `pure-span-mint` feature exposes
    /// [`super::PureSpanProof::mint`] for the evaluator's atom lookup.
    #[inline(always)]
    pub(crate) const fn pure_span_proof() -> super::PureSpanProof {
        super::PureSpanProof(())
    }
}

/// The producer's statement that the span whose polls it batches ran no
/// Lisp and had no side effect a quit could have interrupted.
#[derive(Clone, Copy, Debug)]
pub struct PureSpanProof(());

impl PureSpanProof {
    /// The producer states that its span ran no Lisp, allocated nothing a
    /// caller can observe and stored nothing: a quit delivered at the end of
    /// the span leaves the state a quit at any point inside it would have.
    ///
    /// Crate-private. The sealed mint is [`sealed::pure_span_proof`].
    #[inline(always)]
    pub(crate) const fn span_ran_no_lisp_and_stored_nothing() -> Self {
        sealed::pure_span_proof()
    }

    /// Cross-crate mint for the evaluator's atom-lookup producer.
    ///
    /// Only `neovm-eval` enables `pure-span-mint`. Cargo unifies features
    /// inside one build, so the symbol is visible to other crates once that
    /// dependency is on; the producer guard rejects every other caller.
    /// No other crate may enable the feature.
    #[cfg(feature = "pure-span-mint")]
    #[inline(always)]
    pub const fn mint() -> Self {
        sealed::pure_span_proof()
    }
}

/// How many polls are due (at least one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DuePolls(core::num::NonZeroU32);

impl DuePolls {
    /// One poll.
    pub const ONE: Self = Self(core::num::NonZeroU32::MIN);

    /// The count.
    #[inline(always)]
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// Quit polls are due before the computation goes on with `next`.
#[must_use = "a due poll must run: `resume` (Main) or `preempt` (an owner)"]
#[derive(Debug)]
pub struct PollDue<T, S: PollSpan> {
    next: T,
    due: DuePolls,
    span: core::marker::PhantomData<S>,
}

impl<T> PollDue<T, EachPoint> {
    /// One poll is due before the computation goes on with NEXT.
    #[inline(always)]
    pub fn each_point(next: T) -> Self {
        Self {
            next,
            due: DuePolls::ONE,
            span: core::marker::PhantomData,
        }
    }
}

impl<T> PollDue<T, PureSpan> {
    #[inline(always)]
    fn from_proof(next: T, due: core::num::NonZeroU32, proof: PureSpanProof) -> Self {
        let PureSpanProof(()) = proof;
        Self {
            next,
            due: DuePolls(due),
            span: core::marker::PhantomData,
        }
    }

    /// DUE polls, deferred to the end of a span PROOF says is pure, are due
    /// before the computation goes on with NEXT.
    ///
    /// Public only while `pure-span-mint` is on. That feature exists so
    /// `neovm-eval` can mint a span. Without the feature this stays
    /// crate-private for spans built inside neovm-value.
    #[cfg(feature = "pure-span-mint")]
    #[inline(always)]
    pub fn pure_span(next: T, due: core::num::NonZeroU32, proof: PureSpanProof) -> Self {
        Self::from_proof(next, due, proof)
    }

    /// DUE polls, deferred to the end of a span PROOF says is pure, are due
    /// before the computation goes on with NEXT.
    #[cfg(not(feature = "pure-span-mint"))]
    #[inline(always)]
    pub(crate) fn pure_span(next: T, due: core::num::NonZeroU32, proof: PureSpanProof) -> Self {
        Self::from_proof(next, due, proof)
    }
}

impl<T, S: PollSpan> PollDue<T, S> {
    /// How many polls are due.
    #[inline(always)]
    pub fn due(&self) -> DuePolls {
        self.due
    }

    /// The value the computation goes on with, for rooting it (read only).
    #[inline(always)]
    pub fn live(&self) -> &T {
        &self.next
    }

    /// The carried value, without running the due polls.
    ///
    /// The caller has already run them. [`Self::resume`] runs them and then
    /// yields this same value, so a caller that drops the value after a slow
    /// poll uses this instead of calling `resume` a second time.
    #[inline(always)]
    pub fn into_next(self) -> T {
        self.next
    }

    /// Main's resolution: RUN the due polls through Q, then yield the value.
    /// A poll that does not return (a quit, a `thread-signal`) ends the
    /// computation with its flow.
    #[inline(always)]
    pub fn resume<Q: QuitPoll<T>>(self, q: &mut Q) -> Result<T, Q::Flow> {
        debug_assert!(
            S::BATCHES || self.due.get() == 1,
            "an EachPoint token carries exactly one poll"
        );
        let mut left = self.due.get();
        loop {
            q.quit_poll(&self.next)?;
            left -= 1;
            if left == 0 {
                return Ok(self.next);
            }
        }
    }

    /// An owner's resolution: poll the owner's edge (Q) for each due poll;
    /// a pending stop or interrupt ends the computation with a
    /// [`Preemption`] holding the edge's cause, and nothing the computation
    /// read. The only maker of a [`Preemption`].
    #[inline(always)]
    pub fn preempt<Q: QuitPoll<T>>(self, q: &mut Q) -> Result<T, Preemption<Q::Flow>> {
        debug_assert!(
            S::BATCHES || self.due.get() == 1,
            "an EachPoint token carries exactly one poll"
        );
        let mut left = self.due.get();
        loop {
            if let Err(cause) = q.quit_poll(&self.next) {
                return Err(Preemption { cause });
            }
            left -= 1;
            if left == 0 {
                return Ok(self.next);
            }
        }
    }
}

/// An owner's computation ended at a due poll that found a stop or an
/// interrupt pending, with the edge's CAUSE. Holds nothing the computation
/// read; only [`PollDue::preempt`] makes one.
#[must_use = "a preempted computation parks at the owner's poll and restarts"]
#[derive(Debug, PartialEq, Eq)]
pub struct Preemption<C> {
    cause: C,
}

impl<C> Preemption<C> {
    /// The cause the owner parks with.
    #[inline(always)]
    pub fn into_cause(self) -> C {
        self.cause
    }

    /// The cause, read only.
    #[inline(always)]
    pub fn cause(&self) -> &C {
        &self.cause
    }
}
