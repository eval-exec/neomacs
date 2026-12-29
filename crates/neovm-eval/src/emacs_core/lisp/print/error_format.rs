//! Evaluator-aware value and error-result formatting.
//!
//! This is the printing half of the error boundary. Rendering a value for an
//! error message needs the printer, the evaluator's variable view, and the
//! buffer/window/thread managers for opaque handles. It lives above `error`
//! (which keeps only the typed payloads) so the bottom `neovm-value` layer
//! never reaches up into the printer.

use strum::{EnumString, IntoStaticStr};

use super::PrintOptions;
use neovm_edit::buffer::EmacsBytePos;
use neovm_edit::emacs_core::display_metrics::WindowId;
#[doc(hidden)]
pub use neovm_value::error::{
    EvalError, EvalResult, Flow, FlowKind, FlowRef, LispCondition, SignalData, signal,
};
use neovm_value::errors::signal_matches_condition_value_sym;
use neovm_value::intern::format_symbol_name_for_diagnostic;
use neovm_value::intern::intern;
use neovm_value::value::{Value, ValueKind, VecLikeType};
use std::fmt::{self, Formatter};

/// Format an eval result for the compat test harness (TSV output).
pub fn format_eval_result(result: &Result<Value, EvalError>) -> String {
    match result {
        Ok(value) => format!("OK {}", super::print_value(value)),
        Err(EvalError::Signal {
            symbol,
            data,
            raw_data,
            ..
        }) => {
            let payload = format_signal_payload(raw_data.as_ref(), data);
            format!(
                "ERR ({} {})",
                format_symbol_name_for_diagnostic(*symbol),
                payload
            )
        }
        Err(EvalError::UncaughtThrow { tag, value, .. }) => {
            format!(
                "ERR (no-catch ({} {}))",
                super::print_value(tag),
                super::print_value(value),
            )
        }
        Err(EvalError::Shutdown(request)) => format!("ERR (kill-emacs {})", request.exit_code),
    }
}

fn format_signal_payload(raw_data: Option<&Value>, data: &[Value]) -> String {
    if let Some(raw) = raw_data {
        return super::print_value(raw);
    }
    if data.is_empty() {
        "nil".to_string()
    } else {
        super::print_value(&Value::list(data.to_vec()))
    }
}

#[doc(hidden)]
pub fn format_opaque_handle_in_state(
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
) -> Option<String> {
    match value.kind() {
        ValueKind::Veclike(VecLikeType::Terminal) => {
            crate::emacs_core::eval::lifecycle::print_terminal_handle(value)
        }
        ValueKind::Veclike(VecLikeType::Marker) => {
            let marker = value.as_marker_data()?;
            let mut out = String::from("#<marker ");
            if marker.insertion_type() {
                out.push_str("(moves after insertion) ");
            }
            // T7: read authoritative charpos (1-based Lisp shape) directly
            // from LispMarker, not the deleted stale `position` cache.
            if let Some(buffer_id) = marker.buffer_id()
                && let Some(buffer) = buffers.get(buffer_id)
            {
                out.push_str(&format!(
                    "at {} in {}",
                    marker.charpos.get() + 1,
                    buffer.name_runtime_string_owned()
                ));
            } else {
                out.push_str("in no buffer");
            }
            out.push('>');
            Some(out)
        }
        ValueKind::Veclike(VecLikeType::Overlay) => {
            let overlay = value.as_overlay_data()?;
            if let Some(buffer_id) = overlay.buffer
                && let Some(buffer) = buffers.get(buffer_id)
            {
                let (start, end) = overlay.current_range();
                return Some(format!(
                    "#<overlay from {} to {} in {}>",
                    buffer
                        .emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(start))
                        .as_i64(),
                    buffer
                        .emacs_byte_pos_to_lisp_char_pos(EmacsBytePos::new(end))
                        .as_i64(),
                    buffer.name_runtime_string_owned()
                ));
            }
            Some("#<overlay in no buffer>".to_string())
        }
        ValueKind::Veclike(VecLikeType::Window) => {
            let id = value.as_window_id()?;
            Some(format_window_handle_in_state(buffers, frames, WindowId(id)))
        }
        ValueKind::Veclike(
            kind @ (VecLikeType::Thread | VecLikeType::Mutex | VecLikeType::CondVar),
        ) => {
            let tag = match kind {
                VecLikeType::Thread => "thread",
                VecLikeType::Mutex => "mutex",
                VecLikeType::CondVar => "condvar",
                _ => unreachable!(),
            };
            let _ = threads;
            match value.threading_handle_print_label() {
                Some(neovm_value::value::ThreadingHandlePrintLabel::Named(name)) => Some(format!(
                    "#<{tag} {}>",
                    neovm_value::emacs_char::to_utf8_lossy(name.as_bytes())
                )),
                Some(neovm_value::value::ThreadingHandlePrintLabel::Address(addr)) => {
                    Some(format!("#<{tag} 0x{addr:x}>"))
                }
                None => None,
            }
        }
        ValueKind::Veclike(VecLikeType::Buffer) => {
            let buf_id = value.as_buffer_id()?;
            if let Some(buf) = buffers.get(buf_id) {
                return Some(format!("#<buffer {}>", buf.name_runtime_string_owned()));
            }
            if buffers.dead_buffer_last_name_value(buf_id).is_some() {
                return Some("#<killed buffer>".to_string());
            }
            None
        }
        _ => None,
    }
}

#[doc(hidden)]
pub fn format_window_handle_in_state(
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    window_id: WindowId,
) -> String {
    let sequence = frames.window_sequence_number(window_id);
    if let Some(frame_id) = frames.find_window_frame_id(window_id)
        && let Some(frame) = frames.get(frame_id)
        && let Some(window) = frame.find_window(window_id)
    {
        if let Some(buffer_id) = window.buffer_id()
            && let Some(buffer) = buffers.get(buffer_id)
        {
            return format!(
                "#<window {sequence} on {}>",
                buffer.name_runtime_string_owned()
            );
        }
        return format!(
            "#<window {sequence} on {}>",
            frame.name_runtime_string_owned()
        );
    }
    format!("#<window {sequence}>")
}

/// Build print options the way GNU's printer reads them.
///
/// Every `print-*` name here is a `DEFVAR_LISP` / `DEFVAR_BOOL` that GNU
/// dereferences as a bare C global -- `Vprint_level` at `src/print.c:2531`,
/// `Vprint_length` at `:2256`, and so on -- and the swap-in
/// (`src/data.c:1573-1603`) keeps every one of those globals equal to the
/// *current buffer's* binding. So the reads name the buffer (ledger 196);
/// `lisp/eshell/esh-mode.el` localises `print-level` and `print-length`.
///
/// This is narrower than it looks: when the print STREAM is a buffer, GNU's
/// `PRINTPREPARE` does `set_buffer_internal` on the stream's buffer first,
/// which swaps the binding back OUT -- which is why `prin1-to-string` and
/// `error-message-string` (`src/print.c:1058`, printing into
/// `Vprin1_to_string_buffer`) do not honour a buffer-local `print-level` in
/// either editor. Only a non-buffer stream keeps it swapped in.
///
/// With specbind, dynamic let-bindings are written directly to the obarray,
/// so this correctly handles (let ((print-escape-newlines t)) (format "%S" ...)).
#[doc(hidden)]
pub fn print_options_from_state(
    vars: crate::emacs_core::eval::VariableView<'_>,
    buf: Option<&neovm_edit::buffer::Buffer>,
) -> PrintOptions {
    let print_gensym = vars
        .value_in_buffer_by_name(buf, "print-gensym")
        .is_some_and(|v| v.is_truthy());
    let print_circle = vars
        .value_in_buffer_by_name(buf, "print-circle")
        .is_some_and(|v| v.is_truthy());
    let print_quoted = vars
        .value_in_buffer_by_name(buf, "print-quoted")
        .is_none_or(|v| v.is_truthy());
    let print_symbols_bare = vars
        .value_in_buffer_by_name(buf, "print-symbols-bare")
        .is_some_and(|v| v.is_truthy());
    let print_escape_newlines = vars
        .value_in_buffer_by_name(buf, "print-escape-newlines")
        .is_some_and(|v| v.is_truthy());
    let print_level = vars
        .value_in_buffer_by_name(buf, "print-level")
        .and_then(|v| v.as_fixnum());
    let print_length = vars
        .value_in_buffer_by_name(buf, "print-length")
        .and_then(|v| v.as_fixnum())
        .filter(|&n| n >= 0);
    let print_escape_nonascii = vars
        .value_in_buffer_by_name(buf, "print-escape-nonascii")
        .is_some_and(|v| v.is_truthy());
    let print_escape_multibyte = vars
        .value_in_buffer_by_name(buf, "print-escape-multibyte")
        .is_some_and(|v| v.is_truthy());
    let print_escape_control_characters = vars
        .value_in_buffer_by_name(buf, "print-escape-control-characters")
        .is_some_and(|v| v.is_truthy());
    let print_integers_as_characters = vars
        .value_in_buffer_by_name(buf, "print-integers-as-characters")
        .is_some_and(|v| v.is_truthy());
    let print_continuous_numbering = vars
        .value_in_buffer_by_name(buf, "print-continuous-numbering")
        .is_some_and(|v| v.is_truthy());
    let print_number_table = if print_circle {
        vars.value_in_buffer_by_name(buf, "print-number-table")
            .filter(|v| v.is_hash_table())
    } else {
        None
    };
    let mut opts = PrintOptions::new(print_gensym, print_circle, print_level, print_length);
    opts.charset_text_property = vars
        .value_in_buffer_by_name(buf, "print-charset-text-property")
        .map_or(super::CharsetTextProperty::Guessable, Into::into);
    opts.unreadable_function = vars
        .value_in_buffer_by_name(buf, "print-unreadable-function")
        .filter(|v| !v.is_nil());
    opts.print_quoted = print_quoted;
    opts.print_symbols_bare = print_symbols_bare;
    opts.print_escape_newlines = print_escape_newlines;
    opts.print_escape_nonascii = print_escape_nonascii;
    opts.print_escape_multibyte = print_escape_multibyte;
    opts.print_escape_control_characters = print_escape_control_characters;
    opts.print_integers_as_characters = print_integers_as_characters;
    opts.print_continuous_numbering = print_continuous_numbering;
    opts.print_number_table = print_number_table;
    opts.float_output_format = vars
        .value_in_buffer_by_name(buf, "float-output-format")
        .filter(|v| v.is_string());
    opts
}

#[doc(hidden)]
pub fn print_value_in_state(ctx: &crate::emacs_core::eval::Context, value: &Value) -> String {
    // GNU renders a value to a Rust-side String the way `Ferror_message_string`
    // does: through `Vprin1_to_string_buffer` (`src/print.c:1058`).  That is a
    // buffer stream, so `PRINTPREPARE` makes it current and the caller's
    // buffer-local `print-level` / `print-length` are swapped out. Ledger 196.
    print_value_in_state_with_options(ctx, value, print_options_from_state(ctx.variables(), None))
}

#[doc(hidden)]
pub fn print_value_in_state_with_options(
    ctx: &crate::emacs_core::eval::Context,
    value: &Value,
    options: PrintOptions,
) -> String {
    let number_index = super::begin_world_print_numbering(ctx);
    format_value_in_state_indexed(
        &ctx.obarray,
        &ctx.edit.buffers,
        &ctx.frames,
        &ctx.threads,
        value,
        options,
        Some(number_index.as_ref()),
    )
}

/// Format a value into a `String` using the canonical stateful printer with
/// read-only access to the live buffer/frame/thread managers.
fn format_value_in_state_indexed(
    _obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
    number_index: Option<&std::sync::atomic::AtomicI64>,
) -> String {
    super::string_format::bytes_into_lossy_string(format_value_bytes_in_state_with_options_indexed(
        _obarray,
        buffers,
        frames,
        threads,
        value,
        options,
        number_index,
    ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[doc(hidden)]
pub enum PrintShorthandSymbol {
    #[strum(serialize = "quote")]
    Quote,
    #[strum(serialize = "function")]
    Function,
    #[strum(serialize = "`")]
    Backquote,
    #[strum(serialize = ",")]
    Comma,
    #[strum(serialize = ",@")]
    CommaAt,
}

impl PrintShorthandSymbol {
    #[doc(hidden)]
    pub fn from_lisp_value(value: &Value) -> Option<Self> {
        value.as_bare_symbol_name()?.parse().ok()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn name(self) -> &'static str {
        self.into()
    }
}

#[doc(hidden)]
pub fn print_value_bytes_in_state(
    vars: crate::emacs_core::eval::VariableView<'_>,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
) -> Vec<u8> {
    print_value_bytes_in_state_indexed(vars, buffers, frames, threads, value, None)
}

/// [`print_value_bytes_in_state`] with the World-owned `print_number_index`
/// handle for callers that hold a `Context` (design rev 2 A3).
fn print_value_bytes_in_state_indexed(
    vars: crate::emacs_core::eval::VariableView<'_>,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    number_index: Option<&std::sync::atomic::AtomicI64>,
) -> Vec<u8> {
    let obarray = vars.obarray();
    format_value_bytes_in_state_with_options_indexed(
        obarray,
        buffers,
        frames,
        threads,
        value,
        // Same `Vprin1_to_string_buffer` stream as `print_value_in_state`.
        print_options_from_state(vars, None),
        number_index,
    )
}

/// Byte-producing sibling of [`print_value_in_state_with_options`].  Renders a
/// value as canonical Emacs internal-encoding bytes (eight-bit/non-Unicode as
/// disjoint extended sequences), the form `prin1`/`print` feed straight to the
/// byte print sink (issue #131).
#[doc(hidden)]
pub fn print_value_bytes_in_state_with_options(
    ctx: &crate::emacs_core::eval::Context,
    value: &Value,
    options: PrintOptions,
) -> Vec<u8> {
    let number_index = super::begin_world_print_numbering(ctx);
    format_value_bytes_in_state_with_options_indexed(
        &ctx.obarray,
        &ctx.edit.buffers,
        &ctx.frames,
        &ctx.threads,
        value,
        options,
        Some(number_index.as_ref()),
    )
}

#[doc(hidden)]
pub fn format_value_bytes_in_state_with_options(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
) -> Vec<u8> {
    format_value_bytes_in_state_with_options_indexed(
        obarray, buffers, frames, threads, value, options, None,
    )
}

/// [`format_value_bytes_in_state_with_options`] with the World-owned
/// `print_number_index` handle (design rev 2 A3), unified directly onto the
/// canonical stateful byte printer.
#[doc(hidden)]
pub(crate) fn format_value_bytes_in_state_with_options_indexed(
    _obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
    number_index: Option<&std::sync::atomic::AtomicI64>,
) -> Vec<u8> {
    super::print_value_stateful_bytes_with_env(
        value,
        super::StandalonePrintEnv::new(buffers, frames, threads),
        options,
        number_index,
    )
}

/// Render a value with evaluator-context-aware opaque handle formatting.
pub fn print_value_with_eval(eval: &crate::emacs_core::eval::Context, value: &Value) -> String {
    print_value_in_state(eval, value)
}

/// Render a value as bytes with evaluator-context-aware opaque handle formatting.
pub fn print_value_bytes_with_eval(
    eval: &crate::emacs_core::eval::Context,
    value: &Value,
) -> Vec<u8> {
    let number_index = super::begin_world_print_numbering(eval);
    print_value_bytes_in_state_indexed(
        eval.variables(),
        &eval.edit.buffers,
        &eval.frames,
        &eval.threads,
        value,
        Some(number_index.as_ref()),
    )
}

/// Like [`print_value_bytes_with_eval`], but for a printer whose result becomes a
/// multibyte string (e.g. `format`/`message`'s `%S`, which GNU implements via
/// `Fprin1_to_string` printing into the multibyte `Vprin1_to_string_buffer`).
/// `print_prepare` binds `print-escape-nonascii' for a multibyte target, so a
/// unibyte string's raw high bytes are octal-escaped rather than emitted raw.
pub(crate) fn print_value_bytes_escaped_with_eval(
    eval: &crate::emacs_core::eval::Context,
    value: &Value,
) -> Vec<u8> {
    if let Some(handle) =
        format_opaque_handle_in_state(&eval.edit.buffers, &eval.frames, &eval.threads, value)
    {
        return handle.into_bytes();
    }
    let mut options = print_options_from_state(eval.variables(), None);
    options.print_escape_nonascii = true;
    let number_index = super::begin_world_print_numbering(eval);
    format_value_bytes_in_state_with_options_indexed(
        &eval.obarray,
        &eval.edit.buffers,
        &eval.frames,
        &eval.threads,
        value,
        options,
        Some(number_index.as_ref()),
    )
}

fn print_data_payload_with_eval(eval: &crate::emacs_core::eval::Context, data: &[Value]) -> String {
    if data.is_empty() {
        "nil".to_string()
    } else {
        let parts = data
            .iter()
            .map(|v| print_value_with_eval(eval, v))
            .collect::<Vec<_>>();
        format!("({})", parts.join(" "))
    }
}

fn print_signal_payload_with_eval(
    eval: &crate::emacs_core::eval::Context,
    raw_data: Option<&Value>,
    data: &[Value],
) -> String {
    if let Some(raw) = raw_data {
        return print_value_with_eval(eval, raw);
    }
    print_data_payload_with_eval(eval, data)
}

fn print_data_payload_for_diagnostic(data: &[Value]) -> String {
    if data.is_empty() {
        "nil".to_string()
    } else {
        let rendered =
            super::DiagnosticText::from_values(data, " ", super::DiagnosticBudget::SIGNAL);
        format!("({rendered})")
    }
}

fn print_signal_payload_for_diagnostic(raw_data: Option<&Value>, data: &[Value]) -> String {
    if let Some(raw) = raw_data {
        return super::format_value_for_diagnostic_with_budget(
            raw,
            super::DiagnosticBudget::SIGNAL,
        );
    }
    print_data_payload_for_diagnostic(data)
}

/// Render one signal in Lisp-readable form for diagnostics.
///
/// This intentionally avoids `Debug` on `Value`, which prints heap object
/// identities such as `String@0x...`, and bounds traversal via
/// [`super::DiagnosticBudget::SIGNAL`] so signals carrying large DAGs or
/// closures cannot stall diagnostics or mutate Lisp printer state.
#[doc(hidden)]
pub fn format_signal_data_with_eval(
    _eval: &crate::emacs_core::eval::Context,
    sig: &SignalData,
) -> String {
    let payload = print_signal_payload_for_diagnostic(sig.raw_data.as_ref(), &sig.data);
    let symbol = super::DiagnosticText::from_symbol(sig.symbol, super::DiagnosticBudget::COMPACT);
    format!("({symbol} {payload})")
}

/// Render non-local control flow in Lisp-readable form for diagnostics.
#[doc(hidden)]
pub fn format_flow_with_eval(eval: &crate::emacs_core::eval::Context, flow: &Flow) -> String {
    match flow.kind() {
        FlowRef::Signal(sig) => format_signal_data_with_eval(eval, sig),
        FlowRef::Throw(thrown) => format!(
            "(no-catch ({} {}))",
            super::diagnostic_value_with_budget(&thrown.tag, super::DiagnosticBudget::SIGNAL),
            super::diagnostic_value_with_budget(&thrown.value, super::DiagnosticBudget::SIGNAL),
        ),
        FlowRef::ThreadBlocked(blocked) => {
            format!(
                "(thread-blocked {})",
                super::diagnostic_value_with_budget(
                    &blocked.blocker,
                    super::DiagnosticBudget::SIGNAL,
                )
            )
        }
        FlowRef::Shutdown(request) => format!("(kill-emacs {})", request.exit_code),
    }
}

fn append_print_value_bytes_with_eval(
    eval: &crate::emacs_core::eval::Context,
    value: &Value,
    out: &mut Vec<u8>,
) {
    out.extend_from_slice(&print_value_bytes_with_eval(eval, value));
}

/// Format an eval result for harnesses that have evaluator context and need
/// opaque handle rendering for thread/mutex/condvar/terminal values.
pub fn format_eval_result_with_eval(
    eval: &crate::emacs_core::eval::Context,
    result: &Result<Value, EvalError>,
) -> String {
    match result {
        Ok(value) => format!("OK {}", print_value_with_eval(eval, value)),
        Err(EvalError::Signal {
            symbol,
            data,
            raw_data,
            ..
        }) => {
            let payload = print_signal_payload_with_eval(eval, raw_data.as_ref(), data);
            format!(
                "ERR ({} {})",
                format_symbol_name_for_diagnostic(*symbol),
                payload
            )
        }
        Err(EvalError::UncaughtThrow { tag, value, .. }) => {
            format!(
                "ERR (no-catch ({} {}))",
                print_value_with_eval(eval, tag),
                print_value_with_eval(eval, value),
            )
        }
        Err(EvalError::Shutdown(request)) => format!("ERR (kill-emacs {})", request.exit_code),
    }
}

fn append_signal_payload_bytes_with_eval(
    eval: &crate::emacs_core::eval::Context,
    raw_data: Option<&Value>,
    data: &[Value],
    out: &mut Vec<u8>,
) {
    if let Some(raw) = raw_data {
        append_print_value_bytes_with_eval(eval, raw, out);
    } else if data.is_empty() {
        out.extend_from_slice(b"nil");
    } else {
        out.push(b'(');
        for (idx, item) in data.iter().enumerate() {
            if idx > 0 {
                out.push(b' ');
            }
            append_print_value_bytes_with_eval(eval, item, out);
        }
        out.push(b')');
    }
}

/// Byte-preserving variant of `format_eval_result_with_eval`.
///
/// This preserves non-UTF-8 byte payloads in printed string literals used by
/// vm-compat corpus checks while still applying evaluator-aware opaque-handle
/// rendering for thread/mutex/condvar/terminal values.
pub fn format_eval_result_bytes_with_eval(
    eval: &crate::emacs_core::eval::Context,
    result: &Result<Value, EvalError>,
) -> Vec<u8> {
    let mut out = Vec::new();
    match result {
        Ok(value) => {
            out.extend_from_slice(b"OK ");
            append_print_value_bytes_with_eval(eval, value, &mut out);
        }
        Err(EvalError::Signal {
            symbol,
            data,
            raw_data,
            ..
        }) => {
            out.extend_from_slice(b"ERR (");
            append_print_value_bytes_with_eval(eval, &Value::from_sym_id(*symbol), &mut out);
            out.push(b' ');
            append_signal_payload_bytes_with_eval(eval, raw_data.as_ref(), data, &mut out);
            out.push(b')');
        }
        Err(EvalError::Shutdown(request)) => {
            out.extend_from_slice(format!("ERR (kill-emacs {})", request.exit_code).as_bytes());
        }
        Err(EvalError::UncaughtThrow { tag, value, .. }) => {
            out.extend_from_slice(b"ERR (no-catch (");
            append_print_value_bytes_with_eval(eval, tag, &mut out);
            out.push(b' ');
            append_print_value_bytes_with_eval(eval, value, &mut out);
            out.extend_from_slice(b"))");
        }
    }
    out
}

/// Render an `EvalError` for `Display`.
///
/// Moved verbatim from the inherent Display impl that now lives in the value
/// layer; the printer installs this one algorithm through the one-time hook.
pub(crate) fn format_eval_error(error: &EvalError, f: &mut Formatter<'_>) -> fmt::Result {
    match error {
        EvalError::Signal {
            symbol,
            data,
            raw_data,
            ..
        } => write!(
            f,
            "signal {} {}",
            format_symbol_name_for_diagnostic(*symbol),
            format_signal_payload(raw_data.as_ref(), data),
        ),
        EvalError::UncaughtThrow { tag, value, .. } => write!(
            f,
            "uncaught throw tag={} value={}",
            super::print_value(tag),
            super::print_value(value),
        ),
        EvalError::Shutdown(request) => write!(f, "kill-emacs {}", request.exit_code),
    }
}

/// Install the evaluator's EvalError formatter beside the other one-time hooks.
#[doc(hidden)]
pub fn install_eval_error_format_hook() {
    static FORMATTER: neovm_value::EvalErrorFormatter =
        neovm_value::EvalErrorFormatter::new(format_eval_error);
    // SAFETY: only Context::new_inner and Context::from_dump call this
    // adapter, before exposing the constructed or restored Context. Both
    // seams publish the same process-lifetime descriptor, which delegates
    // to the existing signal/throw formatting algorithm above.
    match unsafe { neovm_value::install_eval_error_formatter(&FORMATTER) } {
        Ok(
            neovm_value::HookInstallStatus::Installed
            | neovm_value::HookInstallStatus::AlreadyInstalled,
        ) => {}
        Err(neovm_value::HookInstallError::DifferentTable) => {
            panic!("Context construction or restore: conflicting EvalError formatter table")
        }
    }
}

/// Convert internal flow to public EvalError.
pub fn map_flow(flow: Flow) -> EvalError {
    match flow.into_kind() {
        FlowKind::Signal(sig) => EvalError::from_signal(*sig),
        FlowKind::Throw(thrown) => EvalError::from_throw(*thrown),
        FlowKind::Shutdown(request) => EvalError::Shutdown(request),
        FlowKind::ThreadBlocked(blocked) => EvalError::signal(
            intern("error"),
            vec![Value::string(format!(
                "Thread blocked on {}",
                super::print_value(&blocked.blocker)
            ))],
            None,
        ),
    }
}

/// `(error-message-string ERROR-DATA)` — format an error for display.
///
/// ERROR-DATA is `(ERROR-SYMBOL . DATA)` as bound by `condition-case`.
/// Looks up `error-message` on the symbol's plist and appends the data.
#[doc(hidden)]
pub fn builtin_error_message_string(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    if args.len() != 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("error-message-string"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }

    // GNU's `Ferror_message_string' (print.c:1046-1051) short-circuits an
    // error of exactly the shape (error STRING) and hands back that very
    // string object, text properties and all.  Every other shape is rendered
    // by printing into `prin1-to-string-buffer' one character at a time, which
    // carries no properties, and the result is read back out with
    // `buffer-string'.  So the fast path is the *only* way a property reaches
    // the caller: a `user-error' message, a file-error, or an (error STRING
    // EXTRA) all come back plain even when their payload was propertized.
    //
    // Routing every other answer through one strip keeps that guarantee in a
    // single place rather than leaving it to each of the branches below.
    if let Some(message) = single_error_string_payload(&args[0]) {
        return Ok(message);
    }
    let rendered = error_message_string_rendered(eval, &args[0])?;
    Ok(match eval.lisp_string(rendered) {
        Some(string) => Value::heap_string(string.without_properties()),
        None => rendered,
    })
}

/// The STRING of an error datum of exactly the shape `(error STRING)`, which
/// GNU returns unchanged.
fn single_error_string_payload(error_data: &Value) -> Option<Value> {
    if !error_data.is_cons() || error_data.cons_car() != Value::symbol("error") {
        return None;
    }
    let tail = error_data.cons_cdr();
    if !tail.is_cons() || !tail.cons_cdr().is_nil() {
        return None;
    }
    let message = tail.cons_car();
    message.as_lisp_string().is_some().then_some(message)
}

fn error_message_string_rendered(
    eval: &mut crate::emacs_core::eval::Context,
    error_data: &Value,
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    // Emacs expects ERROR-DATA to be a list (or nil).
    let (symbol, data) = match error_data.kind() {
        ValueKind::Cons => {
            let pair_car = error_data.cons_car();
            let pair_cdr = error_data.cons_cdr();
            let symbol = match pair_car.as_symbol_id(symbol_mode) {
                Some(symbol) => symbol,
                None => return Ok(Value::string("peculiar error")),
            };
            let rest = error_data_tail_to_vec(pair_cdr);
            (symbol, rest)
        }
        ValueKind::Nil => return Ok(Value::heap_string(lisp_lit("peculiar error"))),
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), *error_data],
            ));
        }
    };

    // GNU `print_error_message` treats a signal as printable when its
    // `error-message` property is a string.  This deliberately includes
    // non-error conditions such as `quit` and `minibuffer-quit`, whose
    // `error-conditions` do not include `error`.
    let error_symbol = intern("error");
    let user_error_symbol = intern("user-error");
    let Some(base_message_value) = eval
        .obarray
        .get_property_id(symbol, intern("error-message"))
    else {
        if data.is_empty() {
            return Ok(Value::heap_string(lisp_lit("peculiar error")));
        }
        let detail = join_lisp(
            data.iter()
                .map(|v| error_arg_lisp(eval, v, ErrorDatumPrintMode::Prin1))
                .collect(),
            ", ",
        );
        return Ok(Value::heap_string(
            lisp_lit("peculiar error: ").concat(&detail),
        ));
    };

    // GNU `print_error_message` passes the `error-message` property of every
    // condition other than plain `error` through `substitute-command-keys`.
    // Besides command substitutions, this applies the user's
    // `text-quoting-style`.  The callback is intentionally a safe funcall:
    // error rendering must keep the original message if the Lisp helper
    // itself signals.  A non-nil, non-string callback result is retained and
    // consequently renders as a peculiar error, matching GNU's downstream
    // printer behavior.
    let base_message_value = if symbol != error_symbol
        && eval
            .obarray
            .symbol_function_id(intern("substitute-command-keys"))
            .is_some()
    {
        let substituted = eval.safe_funcall(
            Value::symbol("substitute-command-keys"),
            vec![base_message_value],
        )?;
        if substituted.is_nil() {
            base_message_value
        } else {
            substituted
        }
    } else {
        base_message_value
    };

    let Some(_) = base_message_value.as_lisp_string() else {
        if data.is_empty() {
            return Ok(Value::heap_string(lisp_lit("peculiar error")));
        }
        let detail = join_lisp(
            data.iter()
                .map(|v| error_arg_lisp(eval, v, ErrorDatumPrintMode::Prin1))
                .collect(),
            ", ",
        );
        return Ok(Value::heap_string(
            lisp_lit("peculiar error: ").concat(&detail),
        ));
    };
    let base_message = error_arg_lisp(eval, &base_message_value, ErrorDatumPrintMode::Princ);

    if data.is_empty() {
        if symbol == error_symbol {
            return Ok(Value::heap_string(lisp_lit("peculiar error")));
        }
        if symbol == user_error_symbol {
            return Ok(Value::heap_string(lisp_lit("")));
        }
        return Ok(Value::heap_string(base_message));
    }

    // `user-error` always renders payload data directly.
    if symbol == user_error_symbol {
        if let Some(first) = data.first().filter(|v| v.as_lisp_string().is_some()) {
            let first_str = error_arg_lisp(eval, first, ErrorDatumPrintMode::Princ);
            let rest = &data[1..];
            if rest.is_empty() {
                return Ok(Value::heap_string(first_str));
            }
            let rest_j = join_lisp(
                rest.iter()
                    .map(|v| error_arg_lisp(eval, v, ErrorDatumPrintMode::Princ))
                    .collect(),
                ", ",
            );
            return Ok(Value::heap_string(
                first_str.concat(&lisp_lit(", ")).concat(&rest_j),
            ));
        }
        let detail = join_lisp(
            data.iter()
                .map(|v| error_arg_lisp(eval, v, ErrorDatumPrintMode::Princ))
                .collect(),
            ", ",
        );
        return Ok(Value::heap_string(detail));
    }

    let is_file_error_family = signal_matches_condition_value_sym(
        &eval.obarray,
        symbol,
        &Value::from_sym_id(intern("file-error")),
        symbol_mode,
    );
    let is_file_locked = symbol == intern("file-locked");

    // `file-locked` is an oddball in Emacs: it always reports "peculiar error"
    // with all payload elements, even if the first datum is a string.
    if is_file_locked {
        let detail = join_lisp(
            data.iter()
                .map(|v| error_arg_lisp(eval, v, ErrorDatumPrintMode::Prin1))
                .collect(),
            ", ",
        );
        return Ok(Value::heap_string(
            lisp_lit("peculiar error: ").concat(&detail),
        ));
    }

    // `error` and file-error-family conditions use a leading string for
    // user-facing detail.
    if symbol == error_symbol || is_file_error_family {
        if let Some(first) = data.first().filter(|v| v.as_lisp_string().is_some()) {
            let first_str = error_arg_lisp(eval, first, ErrorDatumPrintMode::Princ);
            let rest = &data[1..];
            if rest.is_empty() {
                return Ok(Value::heap_string(first_str));
            }
            let print_mode = if symbol == error_symbol {
                ErrorDatumPrintMode::Prin1
            } else {
                ErrorDatumPrintMode::Princ
            };
            let rest_j = join_lisp(
                rest.iter()
                    .map(|v| error_arg_lisp(eval, v, print_mode))
                    .collect(),
                ", ",
            );
            return Ok(Value::heap_string(
                first_str.concat(&lisp_lit(": ")).concat(&rest_j),
            ));
        }

        // `error` and most file-error-family members render peculiar payload
        // data from the second element onward when no leading message string
        // is present.
        if data.len() > 1 {
            let detail = join_lisp(
                data[1..]
                    .iter()
                    .map(|v| error_arg_lisp(eval, v, ErrorDatumPrintMode::Prin1))
                    .collect(),
                ", ",
            );
            return Ok(Value::heap_string(
                lisp_lit("peculiar error: ").concat(&detail),
            ));
        }
        return Ok(Value::heap_string(lisp_lit("peculiar error")));
    }

    let print_mode = if symbol == intern("end-of-file") {
        ErrorDatumPrintMode::Princ
    } else {
        ErrorDatumPrintMode::Prin1
    };
    let detail = join_lisp(
        data.iter()
            .map(|v| error_arg_lisp(eval, v, print_mode))
            .collect(),
        ", ",
    );
    Ok(Value::heap_string(
        base_message.concat(&lisp_lit(": ")).concat(&detail),
    ))
}

fn error_data_tail_to_vec(mut tail: Value) -> Vec<Value> {
    let mut data = Vec::new();
    while tail.is_cons() {
        data.push(tail.cons_car());
        tail = tail.cons_cdr();
    }
    data
}

/// GNU `print_error_message` chooses between `Fprinc` and `Fprin1` for an
/// entire error-data object, not only for string quoting.  Keep that protocol
/// typed so a new condition branch must select the full object printer.
#[derive(Clone, Copy)]
enum ErrorDatumPrintMode {
    Princ,
    Prin1,
}

/// Render an error-data argument as faithful Emacs internal-encoding bytes.
/// Both printer paths are shared with the public Lisp primitives, so buffers,
/// nested strings, opaque handles, and raw unibyte data keep their GNU-visible
/// `princ`/`prin1` distinctions.
fn error_arg_lisp(
    eval: &crate::emacs_core::eval::Context,
    value: &Value,
    mode: ErrorDatumPrintMode,
) -> neovm_value::heap_types::LispString {
    let bytes = match mode {
        ErrorDatumPrintMode::Princ => {
            crate::emacs_core::builtins::misc_eval::print_value_princ_bytes_to_multibyte_buffer(
                eval, value,
            )
        }
        ErrorDatumPrintMode::Prin1 => print_value_bytes_escaped_with_eval(eval, value),
    };
    neovm_value::heap_types::LispString::from_emacs_bytes(bytes)
}

/// A static ASCII message literal as a LispString piece. Built unibyte so it
/// does not force the concatenated result multibyte; `concat` promotes it when a
/// multibyte piece is present.
fn lisp_lit(s: &str) -> neovm_value::heap_types::LispString {
    neovm_value::heap_types::LispString::from_unibyte(s.as_bytes().to_vec())
}

/// Concatenate LispString `items` with `sep` between them, using Emacs string
/// concatenation (which unifies unibyte/multibyte pieces correctly).
fn join_lisp(
    items: Vec<neovm_value::heap_types::LispString>,
    sep: &str,
) -> neovm_value::heap_types::LispString {
    let sep_ls = lisp_lit(sep);
    let mut iter = items.into_iter();
    let Some(mut acc) = iter.next() else {
        return neovm_value::heap_types::LispString::from_unibyte(Vec::new());
    };
    for item in iter {
        acc = acc.concat(&sep_ls).concat(&item);
    }
    acc
}
