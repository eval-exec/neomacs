//! GNU `FOR_EACH_TAIL` for a loop whose body calls Lisp.

use neovm_eval::emacs_core::eval::{Context, SpecpdlRootSlot};
use neovm_value::error::Flow;
use neovm_value::list_scan::GnuTailCycle;
use neovm_value::value::Value;

/// A walk over the live list, not over a copy of it.
///
/// The body can change the list, so each step reads the cdr after the body
/// has run. A circular list signals `circular-list`, and anything but a cons
/// ends the walk. The position lives in a root slot of the caller's specpdl
/// scope, which must outlive the walk.
pub(super) struct LiveTail {
    position: Position,
    tail: SpecpdlRootSlot,
    cycle: GnuTailCycle,
    tortoise: SpecpdlRootSlot,
}

#[derive(Clone, Copy)]
enum Position {
    Start,
    AtElement,
}

impl LiveTail {
    pub(super) fn new(eval: &mut Context, list: Value) -> Self {
        Self {
            position: Position::Start,
            tail: eval.push_specpdl_root_slot(list),
            cycle: GnuTailCycle::new(list),
            tortoise: eval.push_specpdl_root_slot(list),
        }
    }

    /// The next element, or `None` at the end of the list.
    pub(super) fn next(&mut self, eval: &mut Context) -> Result<Option<Value>, Flow> {
        match self.position {
            Position::Start => self.position = Position::AtElement,
            Position::AtElement => {
                let tail = self.rest(eval);
                eval.set_specpdl_root_slot(&self.tail, tail);
                if tail.is_cons() {
                    self.cycle.check(tail)?;
                    eval.set_specpdl_root_slot(&self.tortoise, self.cycle.tortoise());
                    eval.maybe_quit()?;
                }
            }
        }
        let tail = eval.specpdl_root_value(&self.tail);
        Ok(tail.is_cons().then(|| tail.cons_car()))
    }

    /// The list after the current element.
    pub(super) fn rest(&self, eval: &Context) -> Value {
        let tail = eval.specpdl_root_value(&self.tail);
        if tail.is_cons() {
            tail.cons_cdr()
        } else {
            Value::NIL
        }
    }
}
