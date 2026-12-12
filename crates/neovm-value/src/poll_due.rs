//! One "poll due, root first" token.
//!
//! Lead #24498 / #24493, peer #24492 / #24497. The kernel lives here, one
//! crate below the evaluator, so a tail walk with no `Context` can carry the
//! same type as an atom lookup. The span returns [`PollDue`]. The caller
//! publishes roots, then [`PollDue::resume`] polls through a [`QuitPoll`].
//! There is no accessor for the carried value.
//!
//! `resume` may run `due` polls after the span only for [`PureSpan`]: the
//! deferred work had no Lisp-observable effect. [`EachPoint`] is one poll,
//! resolved before the next step. The atom `Fassq` replay is a pure span.
//! `TailWalk::step` is one point.
//!
//! Producers, and the only constructors:
//! - [`PollDue::from_pure_count`], used by the atom lookup
//! - [`PollDue::from_tail_step`], used by `TailWalk::step`
//!
//! [`PollDue::preempt`] is the only maker of [`Preemption`].

use std::marker::PhantomData;
use std::num::NonZeroU32;

use crate::quit::{LeafQuitPoll, poll_quit_for_leaf};

/// How many GNU quit points the deferred span crossed. Never zero: a span
/// that crossed none returns its value directly and mints no token.
pub type DuePolls = NonZeroU32;

/// The span did not mutate Lisp-visible state, so the owed polls may run
/// together after it.
pub enum PureSpan {}

/// The span can mutate Lisp-visible state, so each quit point is resolved
/// before the next step (`due` is 1).
pub enum EachPoint {}

pub trait PollSpan {
    const MAY_BATCH: bool;
}

impl PollSpan for PureSpan {
    const MAY_BATCH: bool = true;
}

impl PollSpan for EachPoint {
    const MAY_BATCH: bool = false;
}

/// Something that can run one GNU quit poll.
///
/// `Context` runs `maybe_quit`. A caller with no `Context` uses
/// [`LeafQuitPoller`], which delegates to [`poll_quit_for_leaf`].
pub trait QuitPoll {
    type Error;
    fn poll_quit(&mut self) -> Result<(), Self::Error>;
}

/// Context-free poller. One call is one [`poll_quit_for_leaf`].
pub struct LeafQuitPoller;

impl QuitPoll for LeafQuitPoller {
    type Error = LeafQuitPoll;

    #[inline(always)]
    fn poll_quit(&mut self) -> Result<(), LeafQuitPoll> {
        match poll_quit_for_leaf() {
            LeafQuitPoll::Continue => Ok(()),
            other => Err(other),
        }
    }
}

/// A quit poll is due. Root and publish live values, then [`Self::resume`]
/// or [`Self::preempt`].
#[must_use = "a quit poll is due: root/publish live values, then resolve it"]
pub struct PollDue<T, S: PollSpan> {
    next: T,
    due: DuePolls,
    _span: PhantomData<S>,
}

impl<T> PollDue<T, PureSpan> {
    /// Producer for a pure span, used by the atom lookup. `polls == 0`
    /// returns the value and mints no token.
    #[inline(always)]
    pub fn from_pure_count(next: T, polls: u32) -> Result<Self, T> {
        match DuePolls::new(polls) {
            Some(due) => Ok(Self {
                next,
                due,
                _span: PhantomData,
            }),
            None => Err(next),
        }
    }
}

impl<T> PollDue<T, EachPoint> {
    /// Producer: `TailWalk::step`. One quit point, resolved before the next
    /// step.
    #[inline(always)]
    pub fn from_tail_step(next: T) -> Self {
        Self {
            next,
            due: DuePolls::MIN,
            _span: PhantomData,
        }
    }
}

impl<T, S: PollSpan> PollDue<T, S> {
    /// Run the owed quit polls, then yield the carried value.
    ///
    /// A pure span may batch every poll after the lookup. An each-point
    /// span must have `due == 1`.
    #[inline(always)]
    pub fn resume<Q: QuitPoll>(self, poller: &mut Q) -> Result<T, Q::Error> {
        debug_assert!(
            S::MAY_BATCH || self.due.get() == 1,
            "PollDue batching is only for a pure span; an effectful span resolves at each quit point"
        );
        let mut left = self.due.get();
        while left != 0 {
            poller.poll_quit()?;
            left -= 1;
        }
        Ok(self.next)
    }

    /// Abandon the carried value without polling. The only maker of
    /// [`Preemption`].
    #[inline(always)]
    pub fn preempt<C>(self, cause: C) -> Preemption<C> {
        Preemption { cause }
    }
}

/// An owner restart. Constructed only by [`PollDue::preempt`].
pub struct Preemption<C> {
    cause: C,
}

impl<C> Preemption<C> {
    #[inline(always)]
    pub fn cause(self) -> C {
        self.cause
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_count_zero_mints_nothing_and_a_leaf_resumes_a_batch() {
        assert!(matches!(
            PollDue::<u8, PureSpan>::from_pure_count(1, 0),
            Err(1)
        ));
        let due = PollDue::<u8, PureSpan>::from_pure_count(4, 2).unwrap();
        assert_eq!(due.resume(&mut LeafQuitPoller).unwrap(), 4);
    }

    #[test]
    fn each_point_preempt_is_the_only_preemption() {
        let due = PollDue::<u8, EachPoint>::from_tail_step(7);
        assert_eq!(due.preempt("park").cause(), "park");
    }
}
