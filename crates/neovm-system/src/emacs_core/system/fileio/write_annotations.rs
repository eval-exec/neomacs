//! The annotations `write-region` intersperses with the text
//! (GNU `build_annotations` and `a_write`, src/fileio.c).

use neovm_edit::buffer::LispCharPos1;
use neovm_eval::emacs_core::builtins::{builtin_car_1, builtin_cdr_1, builtin_setcdr_2};
use neovm_eval::emacs_core::eval::{Context, SpecpdlRootSlot};
use neovm_value::error::{EvalResult, Flow};
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;

/// The merged annotation list.
///
/// This is the Lisp list itself. Annotation functions see it in
/// `write-region-annotations-so-far`, and merging relinks the conses that the
/// functions returned, as GNU's `merge` does. Elements are read when the text
/// is written, so an element of the wrong type matters only if it is reached.
pub(super) struct WriteAnnotations(SpecpdlRootSlot);

impl WriteAnnotations {
    pub(super) fn new(eval: &mut Context) -> Self {
        Self(eval.push_specpdl_root_slot(Value::NIL))
    }

    pub(super) fn clear(&self, eval: &mut Context) {
        eval.set_specpdl_root_slot(&self.0, Value::NIL);
    }

    /// Show the list to the next annotation function.
    pub(super) fn publish(&self, eval: &mut Context) {
        let list = eval.specpdl_root_value(&self.0);
        eval.set_variable("write-region-annotations-so-far", list);
    }

    pub(super) fn merge(&self, eval: &mut Context, newer: Value) -> Result<(), Flow> {
        let roots = eval.save_specpdl_roots();
        let older = eval.specpdl_root_value(&self.0);
        let merged = merge(eval, older, newer);
        eval.restore_specpdl_roots(roots);
        eval.set_specpdl_root_slot(&self.0, merged?);
        Ok(())
    }

    /// GNU `a_write` over SOURCE, the text from START to END.
    ///
    /// The first element whose position is not in the text that is left ends
    /// the annotations. So does an element without a position. A list that is
    /// neither nil nor a cons writes nothing at all.
    pub(super) fn intersperse(
        &self,
        eval: &Context,
        source: &LispString,
        start: LispCharPos1,
        end: LispCharPos1,
    ) -> LispString {
        let mut output = source
            .slice(0, 0)
            .expect("an empty Lisp string prefix is always in bounds");
        let start = start.as_i64();
        let end = end.as_i64();
        let byte_at = |position: i64| {
            let offset = usize::try_from(position - start)
                .expect("a position in the text is not before its start")
                .min(source.schars());
            source.char_to_byte_pos(offset)
        };
        let piece = |from: usize, to: usize| {
            source
                .slice(from, to)
                .expect("character-derived Lisp string slice is in bounds")
        };
        let mut position = start;
        let mut rest = eval.specpdl_root_value(&self.0);
        while rest.is_cons() {
            let annotation = rest.cons_car();
            let next = annotation
                .is_cons()
                .then(|| annotation.cons_car().as_fixnum())
                .flatten()
                .filter(|next| (position..=end).contains(next));
            let Some(next) = next else {
                break;
            };
            output = output.concat(&piece(byte_at(position), byte_at(next)));
            position = next;
            if let Some(text) = annotation.cons_cdr().as_lisp_string() {
                output = output.concat(text);
            }
            rest = rest.cons_cdr();
        }
        if rest.is_nil() || rest.is_cons() {
            output = output.concat(&piece(byte_at(position), source.sbytes()));
        }
        output
    }
}

/// GNU `merge` (src/fns.c) with `car-less-than-car`: relink two lists into
/// one. An element of NEWER precedes an element of OLDER at the same position.
fn merge(eval: &mut Context, older: Value, newer: Value) -> EvalResult {
    let older = eval.push_specpdl_root_slot(older);
    let newer = eval.push_specpdl_root_slot(newer);
    let head = eval.push_specpdl_root_slot(Value::NIL);
    let last = eval.push_specpdl_root_slot(Value::NIL);
    loop {
        let old = eval.specpdl_root_value(&older);
        let new = eval.specpdl_root_value(&newer);
        // One list is used up: the other one is the end of the result.
        if old.is_nil() || new.is_nil() {
            let remainder = if old.is_nil() { new } else { old };
            let end = eval.specpdl_root_value(&last);
            if end.is_nil() {
                return Ok(remainder);
            }
            builtin_setcdr_2(eval, end, remainder)?;
            return Ok(eval.specpdl_root_value(&head));
        }
        let left = builtin_car_1(eval, old)?;
        let right = builtin_car_1(eval, new)?;
        let source = if eval
            .funcall_general(Value::symbol("car-less-than-car"), vec![left, right])?
            .is_truthy()
        {
            &older
        } else {
            &newer
        };
        let taken = eval.specpdl_root_value(source);
        let rest = builtin_cdr_1(eval, taken)?;
        eval.set_specpdl_root_slot(source, rest);
        let end = eval.specpdl_root_value(&last);
        if end.is_nil() {
            eval.set_specpdl_root_slot(&head, taken);
        } else {
            builtin_setcdr_2(eval, end, taken)?;
        }
        eval.set_specpdl_root_slot(&last, taken);
    }
}
