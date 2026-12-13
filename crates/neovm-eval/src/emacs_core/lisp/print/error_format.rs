//! Evaluator-aware value and error-result formatting.
//!
//! This is the printing half of the error boundary. Rendering a value for an
//! error message needs the printer, the evaluator's variable view, and the
//! buffer/window/thread managers for opaque handles. It lives above `error`
//! (which keeps only the typed payloads) so the bottom `neovm-value` layer
//! never reaches up into the printer.

use std::cell::RefCell;

use strum::{EnumString, IntoStaticStr};

use super::PrintOptions;
use super::string_format::{format_lisp_string_bytes_emacs, format_lisp_string_emacs};
use neovm_edit::buffer::EmacsBytePos;
use neovm_edit::emacs_core::display_metrics::WindowId;
#[doc(hidden)]
pub use neovm_value::error::{
    EvalError, EvalResult, Flow, FlowKind, FlowRef, LispCondition, SignalData, signal,
};
use neovm_value::errors::signal_conditions_contain;
use neovm_value::intern::format_symbol_name_for_diagnostic;
use neovm_value::intern::intern;
use neovm_value::value::{Value, ValueKind, VecLikeType};
use std::fmt::{self, Formatter};

thread_local! {
    static FORMAT_OBJECT_STACK: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// Carrier reuse reset: drop the per-thread format object stack. The stack
/// holds only `Copy` object keys; clearing never dereferences a heap object.
#[doc(hidden)]
pub fn reset_error_format_for_carrier() {
    FORMAT_OBJECT_STACK.with(|stack| stack.borrow_mut().clear());
}

/// Debug-only carrier TLS fingerprint for this module's classified record.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        h,
        FORMAT_OBJECT_STACK.with(|stack| stack.borrow().len() as u64),
    );
}

/// Format an eval result for the compat test harness (TSV output).
pub fn format_eval_result(result: &Result<Value, EvalError>) -> String {
    match result {
        Ok(value) => format!("OK {}", super::print_value(value).as_lisp_text()),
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
                super::print_value(tag).as_lisp_text(),
                super::print_value(value).as_lisp_text(),
            )
        }
        Err(EvalError::Shutdown(request)) => format!("ERR (kill-emacs {})", request.exit_code),
    }
}

fn format_signal_payload(raw_data: Option<&Value>, data: &[Value]) -> String {
    if let Some(raw) = raw_data {
        return super::print_value(raw).into_lisp_text();
    }
    if data.is_empty() {
        "nil".to_string()
    } else {
        super::print_value(&Value::list(data.to_vec())).into_lisp_text()
    }
}

#[doc(hidden)]
pub fn format_opaque_handle_in_state(
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
) -> Option<String> {
    if let Some(handle) = crate::emacs_core::eval::lifecycle::print_terminal_handle(value) {
        return Some(handle);
    }
    if neovm_edit::emacs_core::marker::is_marker(value)
        && let Some(marker) = value.as_marker_data()
    {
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
        return Some(out);
    }
    if let Some(overlay) = value.as_overlay_data() {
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
        return Some("#<overlay in no buffer>".to_string());
    }
    if let Some(id) = value.as_window_id() {
        return Some(format_window_handle_in_state(buffers, frames, WindowId(id)));
    }
    if let Some(id) = threads.thread_id_from_handle(value) {
        return Some(format!("#<thread {id}>"));
    }
    if let Some(id) = threads.mutex_id_from_handle(value) {
        return Some(format!("#<mutex {}>", id.native_key()));
    }
    if let Some(id) = threads.condition_variable_id_from_handle(value) {
        return Some(format!("#<condvar {}>", id.native_key()));
    }
    if let Some(buf_id) = value.as_buffer_id() {
        if let Some(buf) = buffers.get(buf_id) {
            return Some(format!("#<buffer {}>", buf.name_runtime_string_owned()));
        }
        if buffers.dead_buffer_last_name_value(buf_id).is_some() {
            return Some("#<killed buffer>".to_string());
        }
    }
    None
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
pub fn print_value_in_state(
    ctx: &crate::emacs_core::eval::Context,
    value: &Value,
) -> super::LispPrinted {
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
) -> super::LispPrinted {
    let number_index = super::begin_world_print_numbering(ctx);
    super::LispPrinted::from_printer(format_value_in_state_indexed(
        &ctx.obarray,
        &ctx.edit.buffers,
        &ctx.frames,
        &ctx.threads,
        value,
        options,
        Some(number_index.as_ref()),
    ))
}

fn format_cycle_stack_index(value: &Value) -> Option<usize> {
    let key = super::default_cycle_candidate_key(value)?;
    FORMAT_OBJECT_STACK.with(|stack| stack.borrow().iter().position(|entry| *entry == key))
}

fn push_format_cycle_object(value: &Value) -> bool {
    let Some(key) = super::default_cycle_candidate_key(value) else {
        return false;
    };
    FORMAT_OBJECT_STACK.with(|stack| stack.borrow_mut().push(key));
    true
}

fn pop_format_cycle_object(pushed: bool) {
    if pushed {
        FORMAT_OBJECT_STACK.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}

fn format_object_stack_len() -> usize {
    FORMAT_OBJECT_STACK.with(|stack| stack.borrow().len())
}

fn truncate_format_object_stack(len: usize) {
    FORMAT_OBJECT_STACK.with(|stack| stack.borrow_mut().truncate(len));
}

fn format_value_in_state(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
) -> String {
    format_value_in_state_indexed(obarray, buffers, frames, threads, value, options, None)
}

/// [`format_value_in_state`] with the World-owned `print_number_index` handle
/// (design rev 2 A3). ONLY the stateful branch needs it: with `print-circle`
/// active that branch prints the whole tree through `PrintState`, so the
/// non-stateful recursion below (which happens only while `print-circle` is
/// nil, where the index is never read) can keep the fallback.
fn format_value_in_state_indexed(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
    number_index: Option<&std::sync::atomic::AtomicI64>,
) -> String {
    let _print_guard = super::enter_print_call(&options);
    if let Some(handle) = format_opaque_handle_in_state(buffers, frames, threads, value) {
        return handle;
    }
    // Use the stateful printer when print-circle, print-level, or print-length
    // are active. This ensures correct handling of shared structure, depth
    // limiting, and length limiting throughout the entire value tree.
    if options.print_circle || options.print_level.is_some() || options.print_length.is_some() {
        return super::print_value_stateful_with_buffers_indexed(
            value,
            Some(buffers),
            options,
            number_index,
        );
    }
    match value.kind() {
        ValueKind::Cons
        | ValueKind::String
        | ValueKind::Veclike(VecLikeType::Vector)
        | ValueKind::Veclike(VecLikeType::Record) => {
            if let Some(index) = format_cycle_stack_index(value) {
                return format!("#{index}");
            }
            let pushed = push_format_cycle_object(value);
            let rendered =
                format_value_in_state_slow(obarray, buffers, frames, threads, value, options);
            pop_format_cycle_object(pushed);
            rendered
        }
        _ => super::print_value_with_options(value, options).into_lisp_text(),
    }
}

fn format_value_in_state_slow(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
) -> String {
    match value.kind() {
        ValueKind::String => {
            let ls = value.as_lisp_string().expect("checked string");
            if options.print_noescape {
                neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes())
            } else if let Some(runs) =
                super::printed_string_property_runs(*value, options.charset_text_property)
            {
                let mut out = String::from("#(");
                out.push_str(&format_lisp_string_emacs(ls, &options));
                for run in runs {
                    out.push(' ');
                    out.push_str(&run.start.to_string());
                    out.push(' ');
                    out.push_str(&run.end.to_string());
                    out.push(' ');
                    out.push_str(&format_value_in_state(
                        obarray, buffers, frames, threads, &run.plist, options,
                    ));
                }
                out.push(')');
                out
            } else {
                format_lisp_string_emacs(ls, &options)
            }
        }
        ValueKind::Cons => {
            if let Some(shorthand) =
                format_list_shorthand_in_state(obarray, buffers, frames, threads, value, options)
            {
                return shorthand;
            }
            let mut out = String::from("(");
            format_cons_in_state(obarray, buffers, frames, threads, value, &mut out, options);
            out.push(')');
            out
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            let mut out = String::from("[");
            let items = value.as_vector_data().unwrap().clone();
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                out.push_str(&format_value_in_state(
                    obarray, buffers, frames, threads, item, options,
                ));
            }
            out.push(']');
            out
        }
        ValueKind::Veclike(VecLikeType::Record) => {
            let mut out = String::from("#s(");
            let items = value.as_record_data().unwrap().clone();
            for (idx, item) in items.iter().enumerate() {
                if let Some(length) = options.print_length
                    && idx as i64 >= length
                {
                    if idx > 0 {
                        out.push(' ');
                    }
                    out.push_str("...");
                    break;
                }
                if idx > 0 {
                    out.push(' ');
                }
                out.push_str(&format_value_in_state(
                    obarray, buffers, frames, threads, item, options,
                ));
            }
            out.push(')');
            out
        }
        _ => super::print_value_with_options(value, options).into_lisp_text(),
    }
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

    #[doc(hidden)]
    pub fn string_form(
        self,
        payload: &Value,
        options: PrintOptions,
    ) -> Option<(&'static str, &Value, PrintOptions)> {
        match self {
            Self::Quote => Some(("'", payload, options)),
            Self::Function => Some(("#'", payload, options)),
            Self::Backquote => Some(("`", payload, options.enter_backquote())),
            Self::Comma => options.allow_unquote_shorthand().then_some((
                ",",
                payload,
                options.exit_backquote(),
            )),
            Self::CommaAt => options.allow_unquote_shorthand().then_some((
                ",@",
                payload,
                options.exit_backquote(),
            )),
        }
    }

    #[doc(hidden)]
    pub fn bytes_form(
        self,
        payload: &Value,
        options: PrintOptions,
    ) -> Option<(&'static [u8], &Value, PrintOptions)> {
        match self {
            Self::Quote => Some((b"'" as &[u8], payload, options)),
            Self::Function => Some((b"#'" as &[u8], payload, options)),
            Self::Backquote => Some((b"`" as &[u8], payload, options.enter_backquote())),
            Self::Comma => options.allow_unquote_shorthand().then_some((
                b"," as &[u8],
                payload,
                options.exit_backquote(),
            )),
            Self::CommaAt => options.allow_unquote_shorthand().then_some((
                b",@" as &[u8],
                payload,
                options.exit_backquote(),
            )),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn name(self) -> &'static str {
        self.into()
    }
}

/// Name-based quote-shorthand payload test, as this printer has always used.
///
/// [`super::quote_payload`] compares symbol identity, which is what GNU's
/// `EQ (XCAR (obj), Qquote)` does for the ordinary printer. This stateful
/// path predates that helper and resolves the shorthand by symbol NAME; seam
/// 2 moves it without changing its output.
fn quote_payload(value: &Value) -> Option<Value> {
    let items = neovm_value::value::list_to_vec(value)?;
    if items.len() != 2 {
        return None;
    }
    if PrintShorthandSymbol::from_lisp_value(&items[0]) == Some(PrintShorthandSymbol::Quote) {
        Some(items[1])
    } else {
        None
    }
}

fn format_list_shorthand_in_state(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
) -> Option<String> {
    let items = neovm_value::value::list_to_vec(value)?;
    if items.len() != 2 {
        return None;
    }

    if items[0].as_bare_symbol_name() == Some("make-hash-table-from-literal") {
        let payload = quote_payload(&items[1])?;
        return Some(format!(
            "#s{}",
            format_value_in_state(obarray, buffers, frames, threads, &payload, options)
        ));
    }

    let shorthand = PrintShorthandSymbol::from_lisp_value(&items[0])?;
    if !options.print_quoted {
        return None;
    }

    let (prefix, quoted, nested_options) = shorthand.string_form(&items[1], options)?;

    Some(format!(
        "{prefix}{}",
        format_value_in_state(obarray, buffers, frames, threads, quoted, nested_options)
    ))
}

fn format_cons_in_state(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    out: &mut String,
    options: PrintOptions,
) {
    let mut cursor = *value;
    let mut first = true;
    let mut maxlen = options.print_length.unwrap_or(i64::MAX);
    let mut tortoise = *value;
    let mut n: i64 = 2;
    let mut m: i64 = 2;
    let mut tortoise_idx: i64 = 0;
    let stack_len = format_object_stack_len();
    loop {
        match cursor.kind() {
            ValueKind::Cons => {
                if first {
                    if maxlen == 0 {
                        out.push_str("...");
                        truncate_format_object_stack(stack_len);
                        return;
                    }
                } else {
                    out.push(' ');
                    maxlen = maxlen.saturating_sub(1);
                    if maxlen <= 0 {
                        out.push_str("...");
                        truncate_format_object_stack(stack_len);
                        return;
                    }

                    n -= 1;
                    if n == 0 {
                        tortoise_idx = tortoise_idx.saturating_add(m);
                        m = m.saturating_mul(2);
                        n = m;
                        tortoise = cursor;
                    } else if neovm_value::value::eq_value(&cursor, &tortoise) {
                        out.push_str(&format!(". #{tortoise_idx}"));
                        truncate_format_object_stack(stack_len);
                        return;
                    }
                }
                let pair_car = cursor.cons_car();
                let pair_cdr = cursor.cons_cdr();
                out.push_str(&format_value_in_state(
                    obarray, buffers, frames, threads, &pair_car, options,
                ));
                cursor = pair_cdr;
                first = false;
            }
            ValueKind::Nil => {
                truncate_format_object_stack(stack_len);
                return;
            }
            _ => {
                if !first {
                    out.push_str(" . ");
                }
                out.push_str(&format_value_in_state(
                    obarray, buffers, frames, threads, &cursor, options,
                ));
                truncate_format_object_stack(stack_len);
                return;
            }
        }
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
    if let Some(handle) = format_opaque_handle_in_state(buffers, frames, threads, value) {
        return handle.into_bytes();
    }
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
/// `print_number_index` handle (design rev 2 A3); see
/// [`format_value_in_state_indexed`] for why only the top-level stateful
/// branch needs it.
#[doc(hidden)]
pub(crate) fn format_value_bytes_in_state_with_options_indexed(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
    number_index: Option<&std::sync::atomic::AtomicI64>,
) -> Vec<u8> {
    let _print_guard = super::enter_print_call(&options);
    if options.print_noescape
        && let Some(id) = value.as_buffer_id()
        && let Some(buffer) = buffers.get(id)
        && let Some(name) = buffer.name_value().as_lisp_string()
    {
        return super::princ_string_bytes(name, options.princ_string_output()).into_owned();
    }
    if let Some(handle) = format_opaque_handle_in_state(buffers, frames, threads, value) {
        return handle.into_bytes();
    }
    // Use the stateful printer when print-circle, print-level, or print-length
    // are active. Its canonical sink is byte-based so byte8/non-Unicode
    // characters survive graph preprocessing and depth/length limiting.
    if options.print_circle || options.print_level.is_some() || options.print_length.is_some() {
        return super::print_value_stateful_bytes_with_buffers_indexed(
            value,
            Some(buffers),
            options,
            number_index,
        );
    }
    match value.kind() {
        ValueKind::Cons => {
            if let Some(index) = format_cycle_stack_index(value) {
                return format!("#{index}").into_bytes();
            }
            let pushed = push_format_cycle_object(value);
            let rendered =
                format_cons_bytes_in_state(obarray, buffers, frames, threads, value, options);
            pop_format_cycle_object(pushed);
            rendered
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            if let Some(index) = format_cycle_stack_index(value) {
                return format!("#{index}").into_bytes();
            }
            let pushed = push_format_cycle_object(value);
            let rendered =
                format_vector_bytes_in_state(obarray, buffers, frames, threads, value, options);
            pop_format_cycle_object(pushed);
            rendered
        }
        ValueKind::String => {
            if let Some(index) = format_cycle_stack_index(value) {
                return format!("#{index}").into_bytes();
            }
            let pushed = push_format_cycle_object(value);
            let rendered =
                format_string_bytes_in_state(obarray, buffers, frames, threads, value, options);
            pop_format_cycle_object(pushed);
            rendered
        }
        ValueKind::Veclike(VecLikeType::Record) => {
            if let Some(index) = format_cycle_stack_index(value) {
                return format!("#{index}").into_bytes();
            }
            let pushed = push_format_cycle_object(value);
            let rendered =
                format_record_bytes_in_state(obarray, buffers, frames, threads, value, options);
            pop_format_cycle_object(pushed);
            rendered
        }
        _ => super::print_value_bytes_with_options(value, options),
    }
}

fn format_string_bytes_in_state(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
) -> Vec<u8> {
    let ls = value.as_lisp_string().expect("checked string");
    if options.print_noescape {
        return super::princ_string_bytes(ls, options.princ_string_output()).into_owned();
    }
    let str_bytes = format_lisp_string_bytes_emacs(ls, &options);
    let Some(runs) = super::printed_string_property_runs(*value, options.charset_text_property)
    else {
        return str_bytes;
    };
    let mut out = Vec::new();
    out.extend_from_slice(b"#(");
    out.extend_from_slice(&str_bytes);
    for run in runs {
        out.push(b' ');
        out.extend_from_slice(run.start.to_string().as_bytes());
        out.push(b' ');
        out.extend_from_slice(run.end.to_string().as_bytes());
        out.push(b' ');
        out.extend(format_value_bytes_in_state_with_options(
            obarray, buffers, frames, threads, &run.plist, options,
        ));
    }
    out.push(b')');
    out
}

fn format_cons_bytes_in_state(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
) -> Vec<u8> {
    if let Some(shorthand) =
        format_list_shorthand_bytes_in_state(obarray, buffers, frames, threads, value, options)
    {
        return shorthand;
    }
    let mut out = Vec::new();
    out.push(b'(');
    append_cons_bytes_in_state(obarray, buffers, frames, threads, value, &mut out, options);
    out.push(b')');
    out
}

fn format_vector_bytes_in_state(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(b'[');
    let Some(values) = value.as_vector_data() else {
        out.push(b']');
        return out;
    };
    for (idx, item) in values.iter().enumerate() {
        if idx > 0 {
            out.push(b' ');
        }
        out.extend(format_value_bytes_in_state_with_options(
            obarray, buffers, frames, threads, &item, options,
        ));
    }
    out.push(b']');
    out
}

fn format_record_bytes_in_state(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"#s(");
    let Some(values) = value.as_record_data() else {
        out.push(b')');
        return out;
    };
    for (idx, item) in values.iter().enumerate() {
        if let Some(length) = options.print_length
            && idx as i64 >= length
        {
            if idx > 0 {
                out.push(b' ');
            }
            out.extend_from_slice(b"...");
            break;
        }
        if idx > 0 {
            out.push(b' ');
        }
        out.extend(format_value_bytes_in_state_with_options(
            obarray, buffers, frames, threads, &item, options,
        ));
    }
    out.push(b')');
    out
}

fn format_list_shorthand_bytes_in_state(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    options: PrintOptions,
) -> Option<Vec<u8>> {
    let items = neovm_value::value::list_to_vec(value)?;
    if items.len() != 2 {
        return None;
    }

    if items[0].as_bare_symbol_name() == Some("make-hash-table-from-literal") {
        let payload = quote_payload(&items[1])?;
        let mut out = Vec::new();
        out.extend_from_slice(b"#s");
        out.extend(format_value_bytes_in_state_with_options(
            obarray, buffers, frames, threads, &payload, options,
        ));
        return Some(out);
    }

    let shorthand = PrintShorthandSymbol::from_lisp_value(&items[0])?;
    if !options.print_quoted {
        return None;
    }

    let (prefix, quoted, nested_options) = shorthand.bytes_form(&items[1], options)?;

    let mut out = Vec::new();
    out.extend_from_slice(prefix);
    out.extend(format_value_bytes_in_state_with_options(
        obarray,
        buffers,
        frames,
        threads,
        quoted,
        nested_options,
    ));
    Some(out)
}

fn append_cons_bytes_in_state(
    obarray: &neovm_value::symbol::Obarray,
    buffers: &neovm_edit::buffer::BufferManager,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    threads: &crate::emacs_core::threads::ThreadManager,
    value: &Value,
    out: &mut Vec<u8>,
    options: PrintOptions,
) {
    let mut cursor = *value;
    let mut first = true;
    let mut maxlen = options.print_length.unwrap_or(i64::MAX);
    let mut tortoise = *value;
    let mut n: i64 = 2;
    let mut m: i64 = 2;
    let mut tortoise_idx: i64 = 0;
    let stack_len = format_object_stack_len();
    loop {
        match cursor.kind() {
            ValueKind::Cons => {
                if first {
                    if maxlen == 0 {
                        out.extend_from_slice(b"...");
                        truncate_format_object_stack(stack_len);
                        return;
                    }
                } else {
                    out.push(b' ');
                    maxlen = maxlen.saturating_sub(1);
                    if maxlen <= 0 {
                        out.extend_from_slice(b"...");
                        truncate_format_object_stack(stack_len);
                        return;
                    }

                    n -= 1;
                    if n == 0 {
                        tortoise_idx = tortoise_idx.saturating_add(m);
                        m = m.saturating_mul(2);
                        n = m;
                        tortoise = cursor;
                    } else if neovm_value::value::eq_value(&cursor, &tortoise) {
                        out.extend_from_slice(format!(". #{tortoise_idx}").as_bytes());
                        truncate_format_object_stack(stack_len);
                        return;
                    }
                }
                let pair_car = cursor.cons_car();
                let pair_cdr = cursor.cons_cdr();
                out.extend(format_value_bytes_in_state_with_options(
                    obarray, buffers, frames, threads, &pair_car, options,
                ));
                cursor = pair_cdr;
                first = false;
            }
            ValueKind::Nil => {
                truncate_format_object_stack(stack_len);
                return;
            }
            _ => {
                if !first {
                    out.extend_from_slice(b" . ");
                }
                out.extend(format_value_bytes_in_state_with_options(
                    obarray, buffers, frames, threads, &cursor, options,
                ));
                truncate_format_object_stack(stack_len);
                return;
            }
        }
    }
}

/// Render a value with evaluator-context-aware opaque handle formatting.
pub fn print_value_with_eval(
    eval: &crate::emacs_core::eval::Context,
    value: &Value,
) -> super::LispPrinted {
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
            .map(|v| print_value_with_eval(eval, v).into_lisp_text())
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
        return print_value_with_eval(eval, raw).into_lisp_text();
    }
    print_data_payload_with_eval(eval, data)
}

fn diagnostic_payload(raw_data: Option<&Value>, data: &[Value]) -> String {
    if let Some(raw) = raw_data {
        return super::diagnostic_repr(raw).to_string();
    }
    if data.is_empty() {
        return "nil".to_string();
    }
    let cap = super::DIAGNOSTIC_PRINT_LENGTH as usize;
    let more = data.len() > cap;
    let mut parts = data
        .iter()
        .take(cap)
        .map(|value| super::diagnostic_repr(value).to_string())
        .collect::<Vec<_>>();
    if more {
        parts.push("...".to_string());
    }
    format!("({})", parts.join(" "))
}

fn bounded_lisp_string_utf8(text: &neovm_value::heap_types::LispString) -> String {
    let bytes = text.as_bytes();
    // Slice raw bytes before lossy UTF-8 conversion so a multi-megabyte error
    // string or `error-message` property never allocates megabytes before the
    // diagnostic byte cap cuts it.
    let prefix_limit = super::DIAGNOSTIC_BYTE_BUDGET
        .saturating_mul(4)
        .saturating_add(16);
    if bytes.len() <= prefix_limit {
        cap_diagnostic_bytes(&neovm_value::emacs_char::to_utf8_lossy(bytes))
    } else {
        let prefix = neovm_value::emacs_char::to_utf8_lossy(&bytes[..prefix_limit]);
        cap_diagnostic_bytes(&format!("{prefix}..."))
    }
}

/// Sink for one `print_error_message` walk (print.c:1144-1165).
///
/// `error-message-string` passes the unbounded Lisp `princ`/`prin1`. The
/// command-loop log passes a bounded printer. This walk is the only place
/// that writes the separator and chooses `princ` or `prin1`, so the two
/// callers cannot diverge on GNU's wording.
trait ErrorMessagePrinter {
    fn write_ascii(&mut self, text: &str);
    fn write_princ(&mut self, eval: &crate::emacs_core::eval::Context, value: Value);
    fn write_prin1(&mut self, eval: &crate::emacs_core::eval::Context, value: Value);
}

/// Unbounded sink used by Lisp `error-message-string`.
struct LispErrorPrinter {
    text: Option<neovm_value::heap_types::LispString>,
}

impl LispErrorPrinter {
    fn push(&mut self, part: neovm_value::heap_types::LispString) {
        self.text = Some(match self.text.take() {
            None => part,
            Some(prev) => prev.concat(&part),
        });
    }

    fn finish(self) -> neovm_value::heap_types::LispString {
        self.text.unwrap_or_else(|| lisp_lit(""))
    }
}

impl ErrorMessagePrinter for LispErrorPrinter {
    fn write_ascii(&mut self, text: &str) {
        self.push(lisp_lit(text));
    }

    fn write_princ(&mut self, eval: &crate::emacs_core::eval::Context, value: Value) {
        self.push(error_arg_lisp(eval, &value, ErrorDatumPrintMode::Princ));
    }

    fn write_prin1(&mut self, eval: &crate::emacs_core::eval::Context, value: Value) {
        self.push(error_arg_lisp(eval, &value, ErrorDatumPrintMode::Prin1));
    }
}

/// Bounded sink the command-loop log passes into `print_error_message`.
struct BoundedErrorPrinter {
    text: String,
}

impl BoundedErrorPrinter {
    fn push(&mut self, extra: &str) {
        if self.text.len() >= super::DIAGNOSTIC_BYTE_BUDGET {
            return;
        }
        self.text.push_str(extra);
    }

    fn finish(self) -> String {
        cap_diagnostic_bytes(&self.text)
    }
}

impl ErrorMessagePrinter for BoundedErrorPrinter {
    fn write_ascii(&mut self, text: &str) {
        self.push(text);
    }

    fn write_princ(&mut self, _eval: &crate::emacs_core::eval::Context, value: Value) {
        if let Some(text) = value.as_lisp_string() {
            // Slice the raw bytes before a lossy conversion so a multi-megabyte
            // error string never allocates ahead of the diagnostic cap.
            self.push(&bounded_lisp_string_utf8(text));
        } else {
            self.push(&super::diagnostic_princ_text(&value));
        }
    }

    fn write_prin1(&mut self, _eval: &crate::emacs_core::eval::Context, value: Value) {
        self.push(&super::diagnostic_repr(&value).to_string());
    }
}

/// Cars of a cons chain, stopping at an atom or a cycle.
///
/// This is `FOR_EACH_TAIL` without signalling `circular-list`: the log must
/// stay bounded, and a dotted cdr (`(arith-error . 42)`) contributes no car.
fn cons_cars(mut tail: Value, cap: Option<usize>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut tortoise = tail;
    let mut step = 0u64;
    while tail.is_cons() {
        if cap.is_some_and(|limit| out.len() >= limit) {
            break;
        }
        out.push(tail.cons_car());
        tail = tail.cons_cdr();
        step += 1;
        if step.is_multiple_of(2) {
            if tortoise.is_cons() {
                tortoise = tortoise.cons_cdr();
            }
            if tortoise.bits() == tail.bits() {
                break;
            }
        }
    }
    out
}

/// Payload cars of a signal, as `Fcdr_safe` of the error cons sees them.
///
/// Lisp `signal` stores the original DATA in `raw_data` even when that DATA
/// is a proper list. An atom (`(arith-error . 42)`) has no cars. A missing
/// raw payload is the vector a Rust `signal` built, which is already a
/// proper list.
fn signal_payload_cars(sig: &SignalData, cap: Option<usize>) -> Vec<Value> {
    if let Some(raw) = sig.raw_data {
        return cons_cars(raw, cap);
    }
    match cap {
        Some(limit) => sig.data.iter().copied().take(limit).collect(),
        None => sig.data.clone(),
    }
}

/// Whether this walk may call `substitute-command-keys`.
///
/// GNU calls it from `print_error_message` (print.c:1107-1114). That call
/// is Lisp-visible: advice on the function runs, and a redefinition can
/// change the text. The command-loop log is not that walk. A tracing level
/// must not be able to run Lisp.
enum ErrorMessageSubstitution {
    /// The `error-message-string` walk. GNU print.c:1107-1114.
    Substitute,
    /// The raw `error-message` property. No function call.
    RawProperty,
}

/// GNU `print_error_message` (print.c:1070-1166), minus the echo-area
/// `message3` return (stream `Qt`), which is not the string or log path.
///
/// `max_tail_items` bounds only the data tail. `None` is the Lisp path.
/// The command-loop log passes [`BoundedErrorPrinter`] so a shared vector
/// is one bounded print, never an unbounded walk. The printer does not
/// choose `princ` versus `prin1`; this function does.
fn print_error_message(
    eval: &mut crate::emacs_core::eval::Context,
    symbol: neovm_value::intern::SymId,
    items: &[Value],
    max_tail_items: Option<usize>,
    substitution: ErrorMessageSubstitution,
    printer: &mut impl ErrorMessagePrinter,
) {
    let error_symbol = intern("error");
    let mut errmsg = Value::NIL;
    let mut tail = items;
    let mut file_error = false;
    if symbol == error_symbol {
        if let Some((first, rest)) = items.split_first() {
            errmsg = *first;
            tail = rest;
        }
    } else {
        let raw_message = eval
            .obarray
            .get_property_id(symbol, intern("error-message"))
            .unwrap_or(Value::NIL);
        // print.c:1107-1114. `safe_funcall` mutes a signal to nil; any other
        // failure also keeps the original property. A nil result is ignored.
        // The diagnostic arm never reaches that call.
        errmsg = match substitution {
            ErrorMessageSubstitution::RawProperty => raw_message,
            ErrorMessageSubstitution::Substitute => {
                let substitute_bound = eval
                    .obarray
                    .symbol_function_id(intern("substitute-command-keys"))
                    .is_some();
                let substituted = if substitute_bound {
                    match eval
                        .safe_funcall(Value::symbol("substitute-command-keys"), vec![raw_message])
                    {
                        Ok(value) => value,
                        Err(_) => Value::NIL,
                    }
                } else {
                    Value::NIL
                };
                if substituted.is_nil() {
                    raw_message
                } else {
                    substituted
                }
            }
        };
        file_error = signal_conditions_contain(
            &eval.obarray,
            symbol,
            intern("file-error"),
            eval.symbol_mode(),
        );
        // print.c:1141. The first datum replaces the property. An atom tail
        // (`(arith-error . 42)`) is not a cons, so the property stands and
        // the atom is not printed.
        if file_error && let Some((first, rest)) = items.split_first() {
            errmsg = *first;
            tail = rest;
        }
    }

    let princ_items =
        file_error || symbol == intern("end-of-file") || symbol == intern("user-error");
    let mut sep: Option<&str> = Some(": ");
    if let Some(text) = errmsg.as_lisp_string() {
        if text.is_empty() {
            // SCHARS == 0: print.c sets sep to NULL and writes no colon.
            sep = None;
        } else {
            printer.write_princ(eval, errmsg);
        }
    } else {
        printer.write_ascii("peculiar error");
    }
    let limit = max_tail_items.unwrap_or(usize::MAX);
    for (index, item) in tail.iter().copied().enumerate() {
        if index >= limit {
            printer.write_ascii(", ...");
            break;
        }
        if let Some(separator) = sep {
            printer.write_ascii(separator);
        }
        sep = Some(", ");
        if princ_items {
            printer.write_princ(eval, item);
        } else {
            printer.write_prin1(eval, item);
        }
    }
}

/// Bounded command-loop log line.
///
/// The same `print_error_message` walk as `error-message-string`, with the
/// raw `error-message` property. The log passes [`BoundedErrorPrinter`] into
/// that walk, so an 80-level shared vector stays inside the print-length and
/// byte budget. It does not call `substitute-command-keys`,
/// `error-message-string`, or the unbounded Lisp printer: a tracing level
/// must not run advice or allocate through Lisp.
#[doc(hidden)]
pub fn diagnostic_command_message(
    eval: &mut crate::emacs_core::eval::Context,
    sig: &SignalData,
) -> String {
    let cap = super::DIAGNOSTIC_PRINT_LENGTH as usize;
    // One past the cap so a longer tail still reports `, ...`.
    let items = signal_payload_cars(sig, Some(cap.saturating_add(1)));
    let mut printer = BoundedErrorPrinter {
        text: String::new(),
    };
    print_error_message(
        eval,
        sig.symbol,
        &items,
        Some(cap),
        ErrorMessageSubstitution::RawProperty,
        &mut printer,
    );
    printer.finish()
}

fn cap_diagnostic_bytes(text: &str) -> String {
    let budget = super::DIAGNOSTIC_BYTE_BUDGET;
    if text.len() <= budget {
        return text.to_string();
    }
    if budget <= 3 {
        return text[..text.floor_char_boundary(budget)].to_string();
    }
    let keep = text.floor_char_boundary(budget - 3);
    let mut out = text[..keep].to_string();
    out.push_str("...");
    out
}

/// Bounded signal text for logs. Does not call the Lisp printer.
#[doc(hidden)]
pub fn diagnostic_signal_data(sig: &SignalData) -> String {
    format!(
        "({} {})",
        format_symbol_name_for_diagnostic(sig.symbol),
        diagnostic_payload(sig.raw_data.as_ref(), &sig.data)
    )
}

/// Bounded `EvalError` text for logs. Does not call the Lisp printer.
///
/// The full `format_eval_error_in_state` is a Lisp-visible carrier (the fatal
/// bootstrap message); the tracing line beside it stays bounded.
#[doc(hidden)]
pub fn diagnostic_eval_error(err: &EvalError) -> String {
    match err {
        EvalError::Signal {
            symbol,
            data,
            raw_data,
            ..
        } => format!(
            "({} {})",
            format_symbol_name_for_diagnostic(*symbol),
            diagnostic_payload(raw_data.as_ref(), data),
        ),
        EvalError::UncaughtThrow { tag, value, .. } => format!(
            "(no-catch ({} {}))",
            super::diagnostic_repr(tag),
            super::diagnostic_repr(value)
        ),
        EvalError::Shutdown(request) => format!("(kill-emacs {})", request.exit_code),
    }
}

/// Bounded control-flow text for logs. Does not call the Lisp printer.
#[doc(hidden)]
pub fn diagnostic_flow(flow: &Flow) -> String {
    match flow.kind() {
        FlowRef::Signal(sig) => diagnostic_signal_data(sig),
        FlowRef::Throw(thrown) => format!(
            "(no-catch ({} {}))",
            super::diagnostic_repr(&thrown.tag),
            super::diagnostic_repr(&thrown.value)
        ),
        FlowRef::ThreadBlocked(blocked) => {
            format!(
                "(thread-blocked {})",
                super::diagnostic_repr(&blocked.blocker)
            )
        }
        FlowRef::Shutdown(request) => format!("(kill-emacs {})", request.exit_code),
    }
}

/// Render one signal in Lisp-readable form for diagnostics.
///
/// This intentionally avoids `Debug` on `Value`, which prints heap object
/// identities such as `String@0x...`.  Runtime diagnostics should show the
/// same string payloads a Lisp user would see.
#[doc(hidden)]
pub fn format_signal_data_with_eval(
    eval: &crate::emacs_core::eval::Context,
    sig: &SignalData,
) -> super::LispPrinted {
    let payload = print_signal_payload_with_eval(eval, sig.raw_data.as_ref(), &sig.data);
    super::LispPrinted::from_printer(format!(
        "({} {})",
        format_symbol_name_for_diagnostic(sig.symbol),
        payload
    ))
}

/// Render non-local control flow in Lisp-readable form for diagnostics.
#[doc(hidden)]
pub fn format_flow_with_eval(
    eval: &crate::emacs_core::eval::Context,
    flow: &Flow,
) -> super::LispPrinted {
    super::LispPrinted::from_printer(match flow.kind() {
        FlowRef::Signal(sig) => format_signal_data_with_eval(eval, sig).into_lisp_text(),
        FlowRef::Throw(thrown) => format!(
            "(no-catch ({} {}))",
            print_value_with_eval(eval, &thrown.tag).as_lisp_text(),
            print_value_with_eval(eval, &thrown.value).as_lisp_text()
        ),
        FlowRef::ThreadBlocked(blocked) => {
            format!(
                "(thread-blocked {})",
                print_value_with_eval(eval, &blocked.blocker).as_lisp_text()
            )
        }
        FlowRef::Shutdown(request) => format!("(kill-emacs {})", request.exit_code),
    })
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
        Ok(value) => format!("OK {}", print_value_with_eval(eval, value).as_lisp_text()),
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
                print_value_with_eval(eval, tag).as_lisp_text(),
                print_value_with_eval(eval, value).as_lisp_text(),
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
            super::print_value(tag).as_lisp_text(),
            super::print_value(value).as_lisp_text(),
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
                super::print_value(&blocked.blocker).as_lisp_text()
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
    args: Vec<Value>,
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
    // Emacs expects ERROR-DATA to be a list (or nil). A non-symbol car is
    // not a condition name; GNU's `Fget` on it is not this port's path.
    let (symbol, items) = match error_data.kind() {
        ValueKind::Cons => {
            let pair_car = error_data.cons_car();
            let pair_cdr = error_data.cons_cdr();
            let symbol = match pair_car.as_symbol_id(symbol_mode) {
                Some(symbol) => symbol,
                None => return Ok(Value::string("peculiar error")),
            };
            (symbol, cons_cars(pair_cdr, None))
        }
        ValueKind::Nil => return Ok(Value::heap_string(lisp_lit("peculiar error"))),
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), *error_data],
            ));
        }
    };
    let mut printer = LispErrorPrinter { text: None };
    print_error_message(
        eval,
        symbol,
        &items,
        None,
        ErrorMessageSubstitution::Substitute,
        &mut printer,
    );
    Ok(Value::heap_string(printer.finish()))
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
