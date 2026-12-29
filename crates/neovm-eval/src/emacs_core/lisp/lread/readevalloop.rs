//! GNU `readevalloop` (`src/lread.c:2160-2358`) over a buffer.
//!
//! `eval-buffer` and `eval-region` are two calls of it. A source file that is
//! loaded with `load-with-code-conversion` comes here too, through
//! `eval-buffer`: GNU takes no other path while a load is in progress.
//!
//! The loop reads from the live buffer, so that forms see and change the text,
//! the point and the narrowing that the next read starts from.

use neovm_edit::buffer::{BufferId, EmacsByteRange};
use neovm_edit::emacs_core::marker::{
    builtin_point_marker_in_buffers, builtin_point_max_marker_in_buffers,
};
use neovm_value::error::{EvalResult, Flow, LispCondition, flow_from_eval_error, signal};
use neovm_value::intern::intern;
use neovm_value::value::Value;

use crate::emacs_core::eval::{Context, SpecBinding};
use crate::emacs_core::value_reader::{
    BufferReadcharOffsetOrigin, LiveReadError, LiveShorthands, LiveStreamSync, SymbolPositionMode,
    read_one_from_buffer_live,
};

/// One run of the loop.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReadEvalLoop {
    pub buffer: BufferId,
    /// The file name for `load-history`, or nil.
    pub source_name: Value,
    pub values: FormValues,
    /// The READ-FUNCTION of `eval-region`.
    pub read_function: Option<Value>,
    pub region: ReadRegion,
}

/// What happens to the value of each form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FormValues {
    Dropped,
    /// Pushed on `values`, and printed to `standard-output`.
    Printed,
}

impl FormValues {
    pub fn from_printflag(printflag: Value) -> Self {
        if printflag.is_nil() {
            Self::Dropped
        } else {
            Self::Printed
        }
    }
}

/// The two shapes of the loop, which GNU tells apart by START.
#[derive(Clone, Copy, Debug)]
pub(super) enum ReadRegion {
    /// Read on from the point of the buffer, whichever buffer is current.
    FromPoint,
    /// Make the buffer current around each read, with point at START and the
    /// accessible part cut at END. After a read START is a marker at the place
    /// where the reader stopped.
    Between { start: Value, end: Value },
}

impl ReadRegion {
    fn push_roots(self, eval: &mut Context) {
        if let Self::Between { start, end } = self {
            eval.push_specpdl_root(start);
            eval.push_specpdl_root(end);
        }
    }
}

/// How much of the source the loop covers, for `load-history`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceCoverage {
    /// All of it: its definitions replace what `load-history` has.
    Entire,
    /// A part: its definitions are added.
    Part,
}

/// Which function reads a form.
#[derive(Clone, Copy, Debug)]
enum FormReader {
    /// The reader itself. `load-read-function` is the symbol `read` by
    /// default, and that primitive on this buffer is the same thing.
    Internal,
    /// `load-read-function`.
    LoadReadFunction(Value),
    /// The READ-FUNCTION argument. The loop ends after a form that leaves
    /// point at the end of the text.
    Argument(Value),
}

/// A form that was read, and whether the loop goes on after it.
struct ReadForm {
    form: Value,
    more: bool,
}

impl ReadEvalLoop {
    pub fn run(self, eval: &mut Context) -> EvalResult {
        let count = eval.specpdl.len();
        let roots = eval.save_specpdl_roots();
        let result = self.run_in_scope(eval, count);
        let result = eval.unbind_to_with_result(count, result);
        eval.restore_specpdl_roots(roots);
        result
    }

    fn run_in_scope(mut self, eval: &mut Context, count: usize) -> EvalResult {
        let buffer = Value::make_buffer(self.buffer);
        eval.push_specpdl_root(buffer);
        eval.push_specpdl_root(self.source_name);
        if let Some(read_function) = self.read_function {
            eval.push_specpdl_root(read_function);
        }
        self.region.push_roots(eval);
        if !self.source_name.is_nil() && !self.source_name.is_string() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), self.source_name],
            ));
        }

        // The forms of a compiled file are expanded already, and so are its
        // shorthands.
        let compiled = self
            .source_name
            .as_lisp_string()
            .is_some_and(|name| name.as_bytes().ends_with(b".elc"));
        let macroexpand = (!compiled)
            .then(|| super::super::load::get_eager_macroexpand_fn(eval))
            .flatten();
        if let Some(macroexpand) = macroexpand {
            eval.push_specpdl_root(macroexpand);
        }

        eval.try_specbind_or_unwind_to(count, intern("standard-input"), buffer)?;
        if compiled {
            eval.try_specbind_or_unwind_to(count, intern("read-symbol-shorthands"), Value::NIL)?;
        }
        let lexical_binding = eval
            .visible_variable_value_or_nil("lexical-binding")
            .is_truthy();
        super::enter_readevalloop_scope(eval, count, lexical_binding)?;

        self.source_name = recorded_source_name(eval, self.source_name)?;
        eval.push_specpdl_root(self.source_name);
        // GNU `loadhist_initialize`.
        let load_list = Value::cons(self.source_name, Value::NIL);
        eval.try_specbind_or_unwind_to(count, intern("current-load-list"), load_list)?;

        let coverage = self.read_and_evaluate_forms(eval, macroexpand)?;
        super::super::load::build_load_history(eval, self.source_name, coverage)?;
        Ok(Value::NIL)
    }

    fn read_and_evaluate_forms(
        &mut self,
        eval: &mut Context,
        macroexpand: Option<Value>,
    ) -> Result<SourceCoverage, Flow> {
        let mut coverage = None;
        let roots = eval.save_specpdl_roots();
        loop {
            // The region has new markers after each read.
            eval.restore_specpdl_roots(roots);
            self.region.push_roots(eval);
            let Some(ReadForm { form, more }) =
                self.read_form_in_its_buffer(eval, &mut coverage)?
            else {
                break;
            };
            self.region.push_roots(eval);
            eval.push_specpdl_root(form);
            super::super::reader::publish_read_symbols(eval, form);
            let value = match macroexpand {
                Some(macroexpand) => super::super::load::eager_expand_eval(eval, form, macroexpand)
                    .map_err(flow_from_eval_error)?,
                None => eval.eval_sub(form)?,
            };
            if self.values == FormValues::Printed {
                eval.push_specpdl_root(value);
                print_form_value(eval, value)?;
            }
            if !more {
                break;
            }
        }
        eval.restore_specpdl_roots(roots);
        Ok(coverage.unwrap_or(SourceCoverage::Part))
    }

    /// Read the next form. For a region, the buffer is current and narrowed
    /// only while the reader runs.
    fn read_form_in_its_buffer(
        &mut self,
        eval: &mut Context,
        coverage: &mut Option<SourceCoverage>,
    ) -> Result<Option<ReadForm>, Flow> {
        if eval.edit.buffers.get(self.buffer).is_none() {
            return Err(killed_buffer());
        }
        let count = eval.specpdl.len();
        let result = self.read_form(eval, coverage);

        // What was read must survive the unwinding, which can run Lisp.
        let roots = eval.save_vm_roots();
        if let Ok(Some(read)) = &result {
            eval.push_vm_frame_root(read.form);
        }
        if let ReadRegion::Between { start, end } = self.region {
            eval.push_vm_frame_root(start);
            eval.push_vm_frame_root(end);
        }
        let unwound = match result {
            Ok(read) => eval
                .unbind_to_with_result(count, Ok(Value::NIL))
                .map(|_| read),
            Err(flow) => eval.unbind_to_with_result(count, Err(flow)).map(|_| None),
        };
        eval.restore_vm_roots(roots);
        unwound
    }

    fn read_form(
        &mut self,
        eval: &mut Context,
        coverage: &mut Option<SourceCoverage>,
    ) -> Result<Option<ReadForm>, Flow> {
        if let ReadRegion::Between { start, end } = self.region {
            self.region = self.enter_region(eval, start, end)?;
            self.region.push_roots(eval);
        }

        let buffer = eval
            .edit
            .buffers
            .get_mut(self.buffer)
            .ok_or_else(killed_buffer)?;
        let accessible = buffer.accessible_emacs_byte_region();
        coverage.get_or_insert_with(|| {
            if buffer.point_emacs_byte_pos().get() == 0
                && accessible.end().get() == buffer.total_emacs_byte_len().get()
            {
                SourceCoverage::Entire
            } else {
                SourceCoverage::Part
            }
        });
        if !super::skip_to_next_form_in_buffer(buffer, accessible.end()) {
            return Ok(None);
        }

        let starts_list = buffer.emacs_byte_at_pos(buffer.point_emacs_byte_pos()) == Some(b'(');
        let input = Value::make_buffer(self.buffer);
        let (form, more) = match self.form_reader(eval, starts_list) {
            FormReader::Internal => (self.read_internally(eval)?, true),
            FormReader::LoadReadFunction(function) => {
                (eval.funcall_general(function, vec![input])?, true)
            }
            FormReader::Argument(function) => {
                let form = eval.funcall_general(function, vec![input])?;
                let at_end = eval.edit.buffers.get(self.buffer).is_none_or(|buffer| {
                    buffer.point_emacs_byte_pos() == buffer.accessible_emacs_byte_region().end()
                });
                (form, !at_end)
            }
        };

        if more && let ReadRegion::Between { end, .. } = self.region {
            let roots = eval.save_vm_roots();
            eval.push_vm_frame_root(form);
            let start = builtin_point_marker_in_buffers(&mut eval.edit.buffers);
            eval.restore_vm_roots(roots);
            self.region = ReadRegion::Between { start: start?, end };
        }
        Ok(Some(ReadForm { form, more }))
    }

    /// Make the buffer current, with point at START and nothing accessible
    /// after END. The caller unwinds it.
    fn enter_region(
        &self,
        eval: &mut Context,
        start: Value,
        mut end: Value,
    ) -> Result<ReadRegion, Flow> {
        eval.record_save_excursion();
        eval.set_current_buffer_unrecorded(self.buffer)?;
        eval.record_save_excursion();
        if let Some(state) = eval.edit.buffers.save_current_restriction_state() {
            eval.specpdl.push(SpecBinding::save_restriction(state));
        }
        let _ = eval
            .edit
            .buffers
            .clear_buffer_labeled_restrictions(self.buffer);

        neovm_edit::emacs_core::buffer::builtin_goto_char_1(eval, start)?;
        if !end.is_nil() {
            let beginning = eval
                .edit
                .buffers
                .get(self.buffer)
                .ok_or_else(killed_buffer)?
                .point_min_lisp_char_pos()
                .as_i64();
            neovm_edit::emacs_core::buffer::builtin_narrow_to_region_2(
                eval,
                Value::fixnum(beginning),
                end,
            )?;
        }
        if end.as_fixnum().is_some() {
            end = builtin_point_max_marker_in_buffers(&mut eval.edit.buffers)?;
        }
        Ok(ReadRegion::Between { start, end })
    }

    /// GNU asks again for every form, so that a form can change the reader of
    /// the next one.
    fn form_reader(&self, eval: &Context, starts_list: bool) -> FormReader {
        let symbol_mode = eval.symbol_mode();
        let variable = |name| {
            eval.builtin_var_value_by_name(name)
                .filter(|value| !value.is_nil())
        };
        if starts_list && variable("purify-flag").is_some() {
            return FormReader::Internal;
        }
        if let Some(function) = self.read_function {
            return FormReader::Argument(function);
        }
        match variable("load-read-function") {
            None => FormReader::Internal,
            Some(function)
                if function.is_symbol_named("read", symbol_mode)
                    && eval
                        .obarray()
                        .symbol_function("read")
                        .is_some_and(|definition| definition.is_subr()) =>
            {
                FormReader::Internal
            }
            Some(function) => FormReader::LoadReadFunction(function),
        }
    }

    /// Read one form at the point of the buffer, and leave point after it, or
    /// where the reader found an error.
    fn read_internally(&self, eval: &mut Context) -> EvalResult {
        let range = {
            let buffer = eval
                .edit
                .buffers
                .get(self.buffer)
                .ok_or_else(killed_buffer)?;
            EmacsByteRange::new(
                buffer.point_emacs_byte_pos(),
                buffer.accessible_emacs_byte_region().end(),
            )
        };
        let read = read_one_from_buffer_live(
            eval,
            self.buffer,
            range,
            BufferReadcharOffsetOrigin::BufferPoint,
            SymbolPositionMode::Bare,
            LiveShorthands::Live,
            LiveStreamSync::BufferPoint(self.buffer),
        );
        match read {
            Ok((form, stopped_at)) => {
                let _ = eval
                    .edit
                    .buffers
                    .goto_buffer_emacs_byte_pos(self.buffer, stopped_at);
                form.ok_or_else(|| {
                    signal(
                        LispCondition::EndOfFile,
                        vec![Value::make_buffer(self.buffer)],
                    )
                })
            }
            Err(LiveReadError::Read(error)) => {
                if let Some(buffer) = eval.edit.buffers.get(self.buffer) {
                    let stopped_at = neovm_edit::buffer::EmacsBytePos::new(error.position)
                        .min(buffer.accessible_emacs_byte_region().end());
                    let _ = eval
                        .edit
                        .buffers
                        .goto_buffer_emacs_byte_pos(self.buffer, stopped_at);
                }
                super::super::reader::reset_obarray_after_reader_error(eval, &error);
                Err(super::super::reader::signal_reader_error_from_buffer(
                    eval,
                    self.buffer,
                    error,
                ))
            }
            Err(LiveReadError::CallbackFlow { flow, .. }) => Err(flow),
        }
    }
}

fn killed_buffer() -> Flow {
    signal(
        LispCondition::Error,
        vec![Value::string("Reading from killed buffer")],
    )
}

/// GNU canonicalizes an absolute name, except while Emacs is being dumped,
/// and records a relative one as it is (lread.c:2225-2227).
fn recorded_source_name(eval: &mut Context, source_name: Value) -> EvalResult {
    let absolute = source_name.as_lisp_string().is_some_and(|name| {
        neovm_value::system_vocab::file_names::file_name_absolute_bytes_p(name.as_bytes())
    });
    if !absolute || eval.visible_variable_value_or_nil("dump-mode").is_truthy() {
        return Ok(source_name);
    }
    crate::emacs_core::eval::lifecycle::expand_file_name_entry(eval, &[source_name, Value::NIL])
}

fn print_form_value(eval: &mut Context, value: Value) -> Result<(), Flow> {
    let values = eval
        .builtin_var_value_by_name("values")
        .unwrap_or(Value::NIL);
    eval.set_variable("values", Value::cons(value, values));
    let to_echo_area = eval.visible_variable_value_or_nil("standard-output") == Value::T;
    if to_echo_area {
        super::super::builtins::builtin_prin1(eval, &[value])?;
    } else {
        super::super::builtins::builtin_print(eval, &[value])?;
    }
    Ok(())
}
