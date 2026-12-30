//! Rooted live cons-list walkers for native loops whose body calls Lisp.
//!
//! A loop whose body evaluates Lisp cannot safely snapshot the list into a
//! `Vec<Value>` upfront (misses live `setcdr` / `setcar` mutations) and cannot
//! hold an unrooted `Value` tail cursor across the call (the collector may
//! reclaim cons cells detached by the body).
//!
//! [`LiveTail`] stores the live cons cursor in a caller-scoped
//! [`SpecpdlRootSlot`] and advances by reading `cdr` *after* the body runs,
//! matching GNU Emacs's `FOR_EACH_TAIL` ([`LiveTail::for_each_tail`]) and raw
//! `for (; CONSP (val); val = XCDR (val))` ([`LiveTail::raw_cons`]) loops.

use neovm_value::error::Flow;
use neovm_value::list_scan::GnuTailCycle;
use neovm_value::value::Value;

use super::{Context, SpecpdlRootSlot};

/// Rooted cursor over a live cons list across Lisp calls.
///
/// Each [`Self::next`] step reads `cdr` after the previous loop body has
/// finished, so mutations performed by the body (such as `setcdr` on the
/// current cell) take effect immediately. Non-cons tails end the walk cleanly.
///
/// The root slot(s) live in the caller's active specpdl root scope
/// (`save_specpdl_roots` / `restore_specpdl_roots`), which must outlive the
/// walk.
pub struct LiveTail {
    position: Position,
    tail: SpecpdlRootSlot,
    cycle: CyclePolicy,
}

#[derive(Clone, Copy)]
enum Position {
    Start,
    AtElement,
}

enum CyclePolicy {
    /// GNU `FOR_EACH_TAIL`: Brent cycle detection (`circular-list`) and
    /// `maybe_quit()` on each advance.
    ForEachTail {
        state: GnuTailCycle,
        tortoise: SpecpdlRootSlot,
    },
    /// GNU `for (; CONSP (val); val = XCDR (val))`: rooted live `cdr` walk
    /// without signaling `circular-list`.
    RawCons,
}

impl LiveTail {
    /// Walk `list` with GNU `FOR_EACH_TAIL` semantics: live `cdr`, Brent
    /// cycle detection signaling `circular-list`, and `maybe_quit()` per step.
    pub fn for_each_tail(eval: &mut Context, list: Value) -> Self {
        Self {
            position: Position::Start,
            tail: eval.push_specpdl_root_slot(list),
            cycle: CyclePolicy::ForEachTail {
                state: GnuTailCycle::new(list),
                tortoise: eval.push_specpdl_root_slot(list),
            },
        }
    }

    /// Walk `list` with GNU `for (; CONSP (val); val = XCDR (val))` semantics:
    /// rooted live `cdr` stopping at any non-cons, without `circular-list`
    /// cycle errors (e.g. `run_hook_with_args`, `handle_fontified_prop`,
    /// `Fgnutls_boot`).
    pub fn raw_cons(eval: &mut Context, list: Value) -> Self {
        Self {
            position: Position::Start,
            tail: eval.push_specpdl_root_slot(list),
            cycle: CyclePolicy::RawCons,
        }
    }

    /// Reuse this walker's specpdl root slot(s) to walk a new `list` from its
    /// head, preserving the existing cycle policy without pushing extra root
    /// slots.
    pub fn reset(&mut self, eval: &mut Context, list: Value) {
        self.position = Position::Start;
        eval.set_specpdl_root_slot(&self.tail, list);
        if let CyclePolicy::ForEachTail { state, tortoise } = &mut self.cycle {
            *state = GnuTailCycle::new(list);
            eval.set_specpdl_root_slot(tortoise, list);
        }
    }

    /// Return the next element (`car`), or `None` once the live tail is no
    /// longer a cons cell.
    pub fn next(&mut self, eval: &mut Context) -> Result<Option<Value>, Flow> {
        match self.position {
            Position::Start => self.position = Position::AtElement,
            Position::AtElement => {
                let tail = self.rest(eval);
                eval.set_specpdl_root_slot(&self.tail, tail);
                if tail.is_cons()
                    && let CyclePolicy::ForEachTail { state, tortoise } = &mut self.cycle
                {
                    state.check(tail)?;
                    eval.set_specpdl_root_slot(tortoise, state.tortoise());
                    eval.maybe_quit()?;
                }
            }
        }
        let tail = eval.specpdl_root_value(&self.tail);
        Ok(tail.is_cons().then(|| tail.cons_car()))
    }

    /// The live tail (`cdr`) after the current element, or `nil` if the walk
    /// is at a non-cons tail.
    pub fn rest(&self, eval: &Context) -> Value {
        let tail = eval.specpdl_root_value(&self.tail);
        if tail.is_cons() {
            tail.cons_cdr()
        } else {
            Value::NIL
        }
    }
}
