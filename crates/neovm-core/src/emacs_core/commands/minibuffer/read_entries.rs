//! Minibuffer read entry points (GNU `minibuf.c` `read_minibuf` and friends).
//!
//! `read-from-minibuffer`, `read-string`, `completing-read`, `read` and the
//! yes-or-no family bind minibuffer/terminal behaviour, so they are R0
//! command-layer entries (STAGE4 design §5) and live in core.  They read
//! evaluator state through `&mut Context` and call the display-side minibuffer
//! window machinery downward; the reader's pure parse machinery stays in eval.

use crate::buffer::{EmacsBytePos, EmacsByteRange};
use crate::emacs_core::error::{
    EvalResult, Flow, FlowKind, FlowResultExt, LispCondition, expect_args, expect_max_args,
    expect_min_args, signal,
};
use crate::emacs_core::eval::{Context, VariableView};
use crate::emacs_core::intern::{intern, resolve_sym};
use crate::emacs_core::keyboard::CommandLoopHost;
use crate::emacs_core::minibuffer::MinibufferManagerExt;
use std::io::Write;

use strum::{EnumString, IntoStaticStr};

use super::window_state::{
    acquire_minibuffer_in_state, activate_minibuffer_window,
    install_minibuffer_ambient_directory_in_state, minibuffer_ambient_directory_in_state,
    record_active_minibuffer_selection, run_minibuffer_mode_if_bound, set_inactive_minibuffer_mode,
};
use crate::emacs_core::reader::{
    CallingFrame, KeyboardInputRuntime, MinibufferBufferUnwind, MinibufferExitDisposition,
    MinibufferInputSource, MinibufferSessionUnwind, ReadSourceObject,
    add_minibuffer_history_after_unwind, current_read_symbol_shorthands, expect_lisp_string,
    finish_minibuffer_result_after_unwind, history_add_new_input_enabled,
    initialize_unbound_minibuffer_history, minibuffer_history_spec, minibuffer_history_string,
    read_from_active_load_cursor, read_from_callable, read_from_string_impl_inner,
    signal_reader_error_from_buffer, signal_reader_error_from_string, stdin_end_of_file_error,
};
use crate::emacs_core::value::{Value, ValueKind, VecLikeType};
use crate::emacs_core::value_reader::SymbolPositionMode;

use super::{MinibufferEntryRejection, RecursiveMinibufferPolicy};

fn reader_initial_contents(
    value: Option<&Value>,
) -> Result<Option<super::MinibufferInitialContents>, Flow> {
    let Some(value) = value else {
        return Ok(None);
    };
    match value.kind() {
        ValueKind::Nil => Ok(None),
        ValueKind::String => Ok(value
            .as_lisp_string()
            .cloned()
            .map(super::MinibufferInitialContents::at_end)),
        ValueKind::Cons => {
            let text_value = value.cons_car();
            let text = text_value.as_lisp_string().cloned().ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), text_value],
                )
            })?;
            let position_value = value.cons_cdr();
            if position_value.is_nil() {
                return Ok(Some(super::MinibufferInitialContents::at_end(text)));
            }
            let position = position_value.as_fixnum().ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("fixnump"), position_value],
                )
            })?;
            let cursor = usize::try_from(position.saturating_sub(1).max(0))
                .map(crate::buffer::CharPos0::new)
                .map_err(|_| signal(LispCondition::EndOfBuffer, vec![]))?;
            super::MinibufferInitialContents::at_character_offset(text, cursor)
                .map(Some)
                .ok_or_else(|| signal(LispCondition::EndOfBuffer, vec![]))
        }
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum RequireMatchSymbol {
    #[strum(to_string = "t")]
    T,
    Confirm,
    ConfirmAfterCompletion,
}

impl RequireMatchSymbol {
    fn from_lisp_value(value: Value) -> Option<Self> {
        value
            .as_bare_symbol_name()
            .and_then(|name| name.parse().ok())
    }
}

fn minibuffer_text_properties_enabled_in_buffer(
    vars: VariableView<'_>,
    buffers: &crate::buffer::BufferManager,
    buffer_id: Option<crate::buffer::BufferId>,
) -> bool {
    let option = intern("minibuffer-allow-text-properties");
    buffer_id
        .and_then(|buffer_id| buffers.get(buffer_id))
        .and_then(|buffer| buffer.get_buffer_local_by_sym_id(option))
        // A localized symbol's ordinary value cell may be cached for a
        // different buffer.  The absence of a local binding means its
        // defcell is authoritative, just as GNU's BLV lookup specifies.
        .or_else(|| vars.default_value(option))
        .is_some_and(|value| value.is_truthy())
}

fn expect_initial_input_stringish(value: &Value) -> Result<(), Flow> {
    reader_initial_contents(Some(value)).map(drop)
}

fn expect_completing_read_initial_input(value: &Value) -> Result<(), Flow> {
    match value.kind() {
        ValueKind::Nil | ValueKind::String => Ok(()),
        ValueKind::Cons => {
            let pair_car = value.cons_car();
            let pair_cdr = value.cons_cdr();
            if !pair_car.is_string() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), pair_car],
                ));
            }
            if !(pair_cdr.is_fixnum() || pair_cdr.as_char().is_some()) {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("number-or-marker-p"), pair_cdr],
                ));
            }
            Ok(())
        }
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
    }
}

/// Semantic result of the recursive command loop.  The command loop's
/// low-level `Flow::Throw` representation must not leak into lifecycle code:
/// only `(throw 'exit nil)` is an accepted minibuffer read; every other flow
/// is an abort that must be propagated after cleanup.
enum MinibufferCommandOutcome {
    Accepted,
    Aborted(Flow),
}

impl MinibufferCommandOutcome {
    fn from_recursive_edit(result: EvalResult) -> Self {
        let result = result.kinded();
        match result {
            Ok(_) => Self::Accepted,
            Err(FlowKind::Throw(ref thrown))
                if thrown.tag.is_bare_symbol_named("exit") && !thrown.value.is_truthy() =>
            {
                Self::Accepted
            }
            Err(flow) => Self::Aborted(Flow::from_kind(flow)),
        }
    }

    fn disposition(&self) -> MinibufferExitDisposition {
        match self {
            Self::Accepted => MinibufferExitDisposition::Accepted,
            Self::Aborted(_) => MinibufferExitDisposition::Aborted,
        }
    }
}

/// `(read &optional STREAM)`
///
/// Read one Lisp expression from STREAM.
/// - If STREAM is a string, read from that string (equivalent to car of read-from-string).
/// - If STREAM is nil, read from `standard-input`.
/// - If STREAM is a buffer, read from buffer at point.
/// - If STREAM is a marker, read from its buffer and advance only the marker.
/// - Any other object is a READCHARFUN: call it with no arguments for each
///   character, and with one character to push that character back
///   (GNU `src/lread.c:323-327`, `486-496`).
pub fn builtin_read(ctx: &mut crate::emacs_core::eval::Context, args: &[Value]) -> EvalResult {
    builtin_read_impl(ctx, args, false)
}

/// Closed dispatch plan for Lisp reader streams after nil has resolved through
/// `standard-input`.  Keeping the opaque load token as its own variant makes
/// that privileged route identity-only; an ordinary symbol can never reach it
/// merely because its printed name happens to match.
#[derive(Clone, Copy, Debug)]
enum ResolvedReadStream {
    Empty,
    String(Value),
    Marker(Value),
    Buffer(crate::buffer::BufferId),
    ActiveLoadCursor,
    Minibuffer,
    /// GNU `init_source` (`src/lread.c:323-327`): anything that is not a
    /// buffer, marker, string, or the load-file sentinel is called as a
    /// READCHARFUN. A non-function signals from that call (`void-function`,
    /// `invalid-function`), not from stream classification.
    Callable(Value),
}

impl ResolvedReadStream {
    fn classify(stream: Value, load_token: crate::emacs_core::eval::LoadReadStreamToken) -> Self {
        match stream.kind() {
            ValueKind::Nil => Self::Empty,
            ValueKind::T => Self::Minibuffer,
            ValueKind::String => Self::String(stream),
            ValueKind::Symbol(symbol) if load_token.identifies(symbol) => Self::ActiveLoadCursor,
            // GNU `Fread` (`src/lread.c:2474-2481`) rewrites `t` to the
            // symbol `read-char`, then that symbol (and only that symbol)
            // selects the minibuffer. An uninterned or other symbol is a
            // normal READCHARFUN.
            ValueKind::Symbol(symbol) if symbol == intern("read-char") => Self::Minibuffer,
            ValueKind::Veclike(VecLikeType::Marker) => Self::Marker(stream),
            ValueKind::Veclike(VecLikeType::Buffer) => {
                Self::Buffer(stream.as_buffer_id().expect("buffer value kind"))
            }
            ValueKind::Symbol(_)
            | ValueKind::Fixnum(_)
            | ValueKind::Cons
            | ValueKind::Float
            | ValueKind::Subr(_)
            | ValueKind::Veclike(_)
            | ValueKind::Unbound
            | ValueKind::Unknown => Self::Callable(stream),
        }
    }
}

/// Closed outcome of the zero-allocation buffer ASCII fixnum reader fast path.
///
/// Any non-trivial token (comments, signs, floats, bignums, symbols, strings,
/// lists, EOF-only whitespace, or non-ASCII bytes) falls back cleanly to the
/// general live buffer reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferReadFastOutcome {
    Fixnum { value: i64, next_pos: EmacsBytePos },
    Fallback,
}

#[inline]
const fn is_lisp_ascii_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

/// ASCII bytes that unambiguously terminate a decimal integer token in GNU
/// `read1` (`src/lread.c`) without being consumed into the token (i.e. GNU
/// `UNREAD`s the delimiter so point stays AT it).
///
/// Deliberately excludes `.` (trailing dot integer or float), `e`/`E`
/// (exponent), `\` (symbol escape), `#`, and all symbol constituents so any
/// ambiguous form falls back to the general reader.
#[inline]
const fn is_unambiguous_fixnum_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b' ' | b'\t' | b'\n' | b'\r' | 0x0C | b'(' | b')' | b'[' | b']' | b'"' | b';'
    )
}

/// Fast path for `(read BUFFER)` when point sits at optional ASCII whitespace
/// followed by an unsigned 1..=18-digit decimal integer terminated by EOF or an
/// unambiguous Lisp delimiter.
///
/// 18 decimal digits (`<= 999_999_999_999_999_999`) are strictly below
/// `MOST_POSITIVE_FIXNUM` (`(1 << 61) - 1 = 2_305_843_009_213_693_951`), so
/// the result is guaranteed to fit in a tagged fixnum without overflow and can
/// never be a symbol (hence `read-symbol-shorthands` and `locate_syms` cannot
/// affect it).
fn try_read_ascii_fixnum_from_buffer(
    buf: &crate::buffer::Buffer,
    start: EmacsBytePos,
    end: EmacsBytePos,
) -> BufferReadFastOutcome {
    #[derive(Clone, Copy)]
    enum State {
        LeadingWhitespace,
        Digits { value: i64, digits: u8 },
    }

    let mut state = State::LeadingWhitespace;
    let mut cursor = start.get();
    let mut terminated: Option<(i64, usize)> = None;
    let mut failed = false;

    let _ =
        buf.try_for_each_emacs_byte_range_chunk::<()>(EmacsByteRange::new(start, end), |chunk| {
            for &byte in chunk {
                match state {
                    State::LeadingWhitespace => {
                        if is_lisp_ascii_whitespace(byte) {
                            cursor += 1;
                        } else if byte.is_ascii_digit() {
                            state = State::Digits {
                                value: i64::from(byte - b'0'),
                                digits: 1,
                            };
                            cursor += 1;
                        } else {
                            failed = true;
                            return Err(());
                        }
                    }
                    State::Digits { value, digits } => {
                        if byte.is_ascii_digit() {
                            if digits >= 18 {
                                failed = true;
                                return Err(());
                            }
                            state = State::Digits {
                                value: value * 10 + i64::from(byte - b'0'),
                                digits: digits + 1,
                            };
                            cursor += 1;
                        } else if is_unambiguous_fixnum_delimiter(byte) {
                            // Leave point AT the delimiter byte, matching GNU `UNREAD(c)`.
                            terminated = Some((value, cursor));
                            return Err(());
                        } else {
                            failed = true;
                            return Err(());
                        }
                    }
                }
            }
            Ok(())
        });

    if failed {
        return BufferReadFastOutcome::Fallback;
    }
    if let Some((value, next_pos)) = terminated {
        return BufferReadFastOutcome::Fixnum {
            value,
            next_pos: EmacsBytePos::new(next_pos),
        };
    }
    match state {
        State::Digits { value, .. } => BufferReadFastOutcome::Fixnum {
            value,
            next_pos: EmacsBytePos::new(cursor),
        },
        State::LeadingWhitespace => BufferReadFastOutcome::Fallback,
    }
}

/// Shared implementation for `read` and `read-positioning-symbols`.
/// In positioned mode, every interned symbol (except nil) is
/// wrapped in a `symbol-with-pos` object carrying GNU's read-character offset.
pub fn builtin_read_impl(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
    locate_syms: bool,
) -> EvalResult {
    let symbol_position_mode = SymbolPositionMode::from(locate_syms);
    expect_max_args("read", &args, 1)?;

    let stream = if args.is_empty() || args[0].is_nil() {
        ctx.builtin_var_value_by_name("standard-input")
            .unwrap_or(Value::NIL)
    } else {
        args[0]
    };

    match ResolvedReadStream::classify(stream, ctx.load_read_stream_token) {
        ResolvedReadStream::Empty => {
            // In batch/non-interactive runs, stdin-backed read signals EOF.
            Err(signal(
                LispCondition::EndOfFile,
                vec![Value::string("End of file during parsing")],
            ))
        }
        ResolvedReadStream::String(stream) => {
            // Read from string
            let shorthands = current_read_symbol_shorthands(ctx);
            let result = read_from_string_impl_inner(
                ctx,
                &vec![stream],
                symbol_position_mode,
                shorthands.as_ref(),
                ctx.symbol_mode(),
            )?;
            // Return just the car (the parsed object)
            match result.kind() {
                ValueKind::Cons => {
                    let pair_car = result.cons_car();
                    crate::emacs_core::reader::publish_read_symbols(ctx, pair_car);
                    Ok(pair_car)
                }
                _ => Ok(result),
            }
        }
        ResolvedReadStream::Marker(stream) => {
            let (buf_id, start, end) = {
                let marker_data = stream.as_marker_data().ok_or_else(|| {
                    signal(
                        LispCondition::Error,
                        vec![Value::string("Marker does not point anywhere")],
                    )
                })?;
                let buf_id = marker_data.buffer_id().ok_or_else(|| {
                    signal(
                        LispCondition::Error,
                        vec![Value::string("Marker does not point anywhere")],
                    )
                })?;
                let buf = ctx.edit.buffers.get(buf_id).ok_or_else(|| {
                    signal(
                        LispCondition::Error,
                        vec![Value::string("Marker does not point anywhere")],
                    )
                })?;
                let max_pos = crate::buffer::EmacsBytePos::new(buf.total_emacs_byte_len().get());
                let start = marker_data.bytepos.min(max_pos);
                let end = buf.accessible_emacs_byte_region().end();
                if start >= end {
                    return Err(ReadSourceObject::Anonymous.end_of_file_error());
                }
                (buf_id, start, end)
            };

            let marker_roots = ctx.save_specpdl_roots();
            ctx.push_specpdl_root(stream);
            let live_result = crate::emacs_core::value_reader::read_one_from_buffer_live(
                ctx,
                buf_id,
                EmacsByteRange::new(start, end),
                crate::emacs_core::value_reader::BufferReadcharOffsetOrigin::Zero,
                symbol_position_mode,
                crate::emacs_core::value_reader::LiveShorthands::Live,
                crate::emacs_core::value_reader::LiveStreamSync::Marker { marker: stream },
            );
            ctx.restore_specpdl_roots(marker_roots);

            match live_result {
                Ok((maybe_value, _)) => {
                    let value = maybe_value
                        .ok_or_else(|| ReadSourceObject::Anonymous.end_of_file_error())?;
                    crate::emacs_core::reader::publish_read_symbols(ctx, value);
                    Ok(value)
                }
                Err(crate::emacs_core::value_reader::LiveReadError::Read(error)) => {
                    crate::emacs_core::reader::reset_obarray_after_reader_error(ctx, &error);
                    Err(signal_reader_error_from_string(error))
                }
                Err(crate::emacs_core::value_reader::LiveReadError::CallbackFlow {
                    flow, ..
                }) => Err(flow),
            }
        }
        ResolvedReadStream::Buffer(buf_id) => {
            // GNU reads a buffer stream through `readchar`, which advances
            // point as it consumes.  A reader error therefore leaves point
            // where reading STOPPED, not where it started -- `end-of-file` on
            // an unterminated form lands at point-max, and a bad token lands on
            // the offending character.  Callers depend on that: the semantic
            // elisp fontifier runs
            //   (while (< (point) end) (ignore-errors (read ...)))
            // over a buffer that is routinely incomplete mid-edit, and makes
            // progress only because the failed read still moved point.
            // Restoring point on error spun that loop forever (issue #375).
            let (start, end, fast_fixnum) =
                {
                    let buf = ctx.edit.buffers.get(buf_id).ok_or_else(|| {
                        signal("error", vec![Value::string("Buffer does not exist")])
                    })?;

                    let start = buf.point_emacs_byte_pos();
                    let end = buf.accessible_emacs_byte_region().end();
                    if start >= end {
                        return Err(ReadSourceObject::Buffer(Value::make_buffer(buf_id))
                            .end_of_file_error());
                    }
                    let fast_fixnum = try_read_ascii_fixnum_from_buffer(buf, start, end);
                    (start, end, fast_fixnum)
                };

            if let BufferReadFastOutcome::Fixnum { value, next_pos } = fast_fixnum {
                let _ = ctx
                    .edit
                    .buffers
                    .goto_buffer_emacs_byte_pos(buf_id, next_pos);
                return Ok(Value::fixnum(value));
            }

            let (maybe_value, new_pt) =
                match crate::emacs_core::value_reader::read_one_from_buffer_live(
                    ctx,
                    buf_id,
                    EmacsByteRange::new(start, end),
                    crate::emacs_core::value_reader::BufferReadcharOffsetOrigin::BufferPoint,
                    symbol_position_mode,
                    crate::emacs_core::value_reader::LiveShorthands::Live,
                    crate::emacs_core::value_reader::LiveStreamSync::BufferPoint(buf_id),
                ) {
                    Ok(result) => result,
                    Err(crate::emacs_core::value_reader::LiveReadError::Read(error)) => {
                        let current_end = ctx
                            .edit
                            .buffers
                            .get(buf_id)
                            .map(|buf| buf.accessible_emacs_byte_region().end())
                            .unwrap_or(end);
                        let stopped_at = EmacsBytePos::new(error.position).min(current_end);
                        let _ = ctx
                            .edit
                            .buffers
                            .goto_buffer_emacs_byte_pos(buf_id, stopped_at);
                        crate::emacs_core::reader::reset_obarray_after_reader_error(ctx, &error);
                        return Err(signal_reader_error_from_buffer(ctx, buf_id, error));
                    }
                    Err(crate::emacs_core::value_reader::LiveReadError::CallbackFlow {
                        flow,
                        ..
                    }) => return Err(flow),
                };

            let _ = ctx.edit.buffers.goto_buffer_emacs_byte_pos(buf_id, new_pt);
            let value = maybe_value.ok_or_else(|| {
                ReadSourceObject::Buffer(Value::make_buffer(buf_id)).end_of_file_error()
            })?;
            crate::emacs_core::reader::publish_read_symbols(ctx, value);
            Ok(value)
        }
        ResolvedReadStream::ActiveLoadCursor => {
            read_from_active_load_cursor(ctx, symbol_position_mode)
        }
        ResolvedReadStream::Callable(stream) => {
            read_from_callable(ctx, stream, symbol_position_mode)
        }
        ResolvedReadStream::Minibuffer => {
            // GNU `Fread` and `Fread_positioning_symbols` (lread.c:2474-2481,
            // 2503-2508): a `t` stream, including the batch default
            // `standard-input` = t that `(read)` reaches with no argument,
            // returns `(read-minibuffer "Lisp expression: ")` through the
            // function cell.  The Lisp definition (simple.el:1984) reads with
            // `read-from-minibuffer`, READ=t and `minibuffer-history`, which in
            // `--batch` reads one line from stdin.  Neither entry passes
            // symbol positions to it.
            ctx.apply(
                Value::symbol("read-minibuffer"),
                vec![Value::string("Lisp expression: ")],
            )
        }
    }
}

/// `(read-from-minibuffer PROMPT &optional INITIAL KEYMAP READ HIST DEFAULT INHERIT-INPUT-METHOD)`
///
/// Read a string from the minibuffer.
/// In interactive mode, sets up the minibuffer buffer, enters recursive-edit,
/// and returns the user's input when they press RET (exit-minibuffer).
/// In batch mode, reads one line from standard input and applies the same
/// READ/DEFAULT result processing as an interactive minibuffer read.
pub(crate) fn builtin_read_from_minibuffer(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(result) = builtin_read_from_minibuffer_in_runtime(eval, &args)? {
        return Ok(result);
    }
    finish_read_from_minibuffer_in_eval(eval, &args)
}

/// GNU `barf_if_interaction_inhibited` (src/minibuf.c): signal `inhibited-interaction`, without
/// data, when `inhibit-interaction` is non-nil.  GNU calls it before anything else in
/// `read-from-minibuffer` and the `read-char` family, so it also stops batch reads from stdin.
pub(crate) fn barf_if_interaction_inhibited(eval: &Context) -> Result<(), Flow> {
    if eval
        .builtin_var_value_by_name("inhibit-interaction")
        .is_some_and(|v| v.is_truthy())
    {
        return Err(signal("inhibited-interaction", vec![]));
    }
    Ok(())
}

fn read_from_stdin_noninteractive(eval: &mut Context, prompt: &str) -> EvalResult {
    // Only the blocking OS stdout flush + stdin read runs while Main's QSBR
    // participant is suspended; Lisp Value allocation and error construction
    // run after re-pinning (G6 F6).
    let read_result = eval.with_reclaim_suspended_for_os_wait(
        "minibuffer::read_from_stdin_noninteractive",
        |_token| {
            print!("{prompt}");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).map(|n| (n, line))
        },
    );
    match read_result {
        Ok((0, _)) => Err(stdin_end_of_file_error()),
        Ok((_, line)) => {
            let input = line.trim_end_matches(['\n', '\r']);
            Ok(Value::string(input))
        }
        Err(_) => Err(stdin_end_of_file_error()),
    }
}

/// GNU's `read-minibuffer-restore-windows` policy, made exhaustive at the
/// runtime boundary shared by interpreted and byte-compiled minibuffer reads.
///
/// GNU `read_minibuf` installs the saved configuration as an unwind action, so
/// it runs after `minibuffer-exit-hook` and minibuffer teardown for normal
/// return, `C-g`, and errors alike.  Keeping this as an enum prevents a caller
/// from representing “restoration requested but no configuration captured”.
#[derive(Clone, Copy, Debug)]
enum MinibufferWindowRestoration {
    KeepChanges,
    Restore(MinibufferWindowRestorationPlan),
}

/// The one- or two-frame restore stack installed by GNU `read_minibuf`.
/// Caller is recorded first and the separate minibuffer-owner frame second,
/// so specpdl LIFO restores the owner frame before the caller configuration.
#[derive(Clone, Copy, Debug)]
struct MinibufferWindowRestorationPlan {
    caller: crate::emacs_core::builtins::SavedWindowConfiguration,
    minibuffer_owner: Option<crate::emacs_core::builtins::SavedWindowConfiguration>,
}

/// GNU's `read_minibuffer_restore_windows` -- the `DEFVAR_BOOL` cell
/// (`src/minibuf.c:2706`) that `read_minibuf` dereferences at
/// `src/minibuf.c:695` and `:702`.
///
/// A named predicate rather than an inline read because GNU's C reads one
/// `bool` global in two places, and because the swap-in
/// (`src/data.c:1573-1603`) means that global is the *current buffer's*
/// binding whenever a buffer has localised it (ledger 196).
pub(crate) fn minibuffer_restore_windows_requested(eval: &Context) -> bool {
    eval.variables()
        .value_in_buffer_by_name(
            eval.edit.buffers.current_buffer(),
            "read-minibuffer-restore-windows",
        )
        .is_some_and(|value| value.is_truthy())
}

impl MinibufferWindowRestoration {
    fn capture(eval: &mut Context) -> Result<Self, Flow> {
        if !minibuffer_restore_windows_requested(eval) {
            return Ok(Self::KeepChanges);
        }

        let caller =
            crate::emacs_core::builtins::SavedWindowConfiguration::capture(eval, Value::NIL)?;
        let selected_frame = eval.frame_manager().selected_frame().map(|frame| frame.id);
        let minibuffer_owner = eval
            .frame_manager()
            .selected_frame()
            .and_then(|frame| frame.minibuffer_window)
            .and_then(|window| eval.frame_manager().find_window_frame_id(window))
            .filter(|owner| Some(*owner) != selected_frame)
            .map(|owner| {
                crate::emacs_core::builtins::SavedWindowConfiguration::capture(
                    eval,
                    Value::make_frame(owner.0),
                )
            })
            .transpose()?;
        Ok(Self::Restore(MinibufferWindowRestorationPlan {
            caller,
            minibuffer_owner,
        }))
    }

    fn record(&self, eval: &mut Context) {
        if let Self::Restore(plan) = *self {
            eval.record_native_unwind(
                crate::emacs_core::eval::NativeUnwindAction::RestoreWindowConfiguration {
                    configuration: plan.caller,
                    options: crate::emacs_core::builtins::WindowConfigurationRestoreOptions {
                        selected_frame:
                            crate::emacs_core::builtins::SelectedFrameRestoration::KeepSelected,
                        minibuffer_window:
                            crate::emacs_core::builtins::MinibufferWindowRestoration::KeepCurrent,
                    },
                },
            );
            if let Some(configuration) = plan.minibuffer_owner {
                eval.record_native_unwind(
                    crate::emacs_core::eval::NativeUnwindAction::RestoreWindowConfiguration {
                        configuration,
                        options: crate::emacs_core::builtins::WindowConfigurationRestoreOptions {
                            selected_frame: crate::emacs_core::builtins::SelectedFrameRestoration::RestoreSaved,
                            minibuffer_window:
                                crate::emacs_core::builtins::MinibufferWindowRestoration::KeepCurrent,
                        },
                    },
                );
            }
        }
    }
}

/// Everything GNU captures at the boundary of one interactive read.
///
/// Keeping the caller identity beside the configuration stack makes the
/// required post-unwind frame selection impossible to forget or accidentally
/// apply before the configurations have been restored.
#[derive(Clone, Copy, Debug)]
struct MinibufferInvocationRestoration {
    calling_frame: Option<CallingFrame>,
    windows: MinibufferWindowRestoration,
}

impl MinibufferInvocationRestoration {
    fn capture(eval: &mut Context) -> Result<Self, Flow> {
        Ok(Self {
            calling_frame: eval
                .frame_manager()
                .selected_frame()
                .map(|frame| CallingFrame(frame.id)),
            windows: MinibufferWindowRestoration::capture(eval)?,
        })
    }

    fn record(&self, eval: &mut Context) {
        self.windows.record(eval);
    }

    fn select_calling_frame(&self, eval: &mut Context) -> EvalResult {
        // GNU `read_minibuf` explicitly reselects the invoking frame after
        // `unbind_to` has restored the owner/caller configuration stack.  The
        // restore options intentionally keep the then-current selected frame,
        // so this final step is distinct from configuration restoration.
        if let Some(calling_frame) = self.calling_frame
            && eval.frame_manager().get(calling_frame.0).is_some()
        {
            super::redisplay::publish_frame_switch(eval, calling_frame.0);
            let _ = eval.frame_manager_mut().select_frame(calling_frame.0);
        }
        crate::emacs_core::frame::sync_gui_frame_focus_redirects(eval)
    }
}

pub(crate) fn finish_read_from_minibuffer_in_eval(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    finish_read_from_minibuffer_in_eval_with_setup(eval, args, |_| Ok(Value::NIL))
}

pub(crate) fn finish_read_from_minibuffer_in_eval_with_setup(
    eval: &mut Context,
    args: &[Value],
    run_before_setup_hook: impl FnMut(&mut Context) -> EvalResult,
) -> EvalResult {
    // There is one production lifecycle implementation for interpreted and
    // byte-compiled callers.  Keeping the evaluator path as a thin adapter
    // prevents the two paths from acquiring different early-return holes.
    finish_read_from_minibuffer_in_vm_runtime_interactive(eval, args, run_before_setup_hook)
}

pub(crate) fn builtin_read_from_minibuffer_in_runtime(
    runtime: &mut Context,
    args: &[Value],
) -> Result<Option<Value>, Flow> {
    barf_if_interaction_inhibited(runtime)?;
    expect_min_args("read-from-minibuffer", args, 1)?;
    expect_max_args("read-from-minibuffer", args, 7)?;
    let prompt = expect_lisp_string(&args[0])?;
    if let Some(initial) = args.get(1) {
        expect_initial_input_stringish(initial)?;
    }

    match runtime.minibuffer_input_source() {
        MinibufferInputSource::CommandLoop => Ok(None),
        MinibufferInputSource::StandardInput => {
            let prompt_utf8 = crate::emacs_core::emacs_char::to_utf8_lossy(prompt.as_bytes());
            let result = read_from_stdin_noninteractive(runtime, &prompt_utf8)?;
            let result = expect_lisp_string(&result)?;
            let read = args.get(3).copied().unwrap_or(Value::NIL);
            let default = args.get(5).copied().unwrap_or(Value::NIL);
            finish_minibuffer_result_after_unwind(runtime, result, read, default).map(Some)
        }
    }
}

// ---------------------------------------------------------------------------
// 6. read-string
// ---------------------------------------------------------------------------

/// Mirror GNU Emacs `Fread_string` (`src/minibuf.c:1446-1447`):
///   if (STRINGP (val) && SCHARS (val) == 0 && !NILP (default_value))
///     val = CONSP (default_value) ? XCAR (default_value) : default_value;
pub(super) fn apply_empty_string_default(val: Value, default: Value) -> Value {
    if !default.is_nil()
        && val
            .as_lisp_string()
            .is_some_and(|s| s.as_bytes().is_empty())
    {
        if default.is_cons() {
            default.cons_car()
        } else {
            default
        }
    } else {
        val
    }
}

/// `(read-string PROMPT &optional INITIAL HISTORY DEFAULT INHERIT-INPUT-METHOD)`
///
/// Read a string from the minibuffer.  Delegates to `read-from-minibuffer`.
pub(crate) fn builtin_read_string(eval: &mut Context, args: &[Value]) -> EvalResult {
    if let Some(result) = builtin_read_string_in_runtime(eval, &args)? {
        return Ok(result);
    }
    finish_read_string_in_eval(eval, &args)
}

pub(crate) fn finish_read_string_in_eval(eval: &mut Context, args: &[Value]) -> EvalResult {
    // Mirror GNU `Fread_string` (`src/minibuf.c:1441`): clear any ambient
    // `minibuffer-completion-table` for the duration of the read so a
    // recursive `read-string` never inherits the outer completion table.
    let specpdl_count = eval.specpdl().len();
    eval.try_specbind_or_unwind_to(
        specpdl_count,
        intern("minibuffer-completion-table"),
        Value::NIL,
    )?;
    let result = finish_read_string_with_minibuffer(args, |minibuffer_args| {
        finish_read_from_minibuffer_in_eval(eval, minibuffer_args)
    });
    eval.unbind_to_with_result(specpdl_count, result)
}

pub(crate) fn builtin_read_string_in_runtime(
    runtime: &mut Context,
    args: &[Value],
) -> Result<Option<Value>, Flow> {
    expect_min_args("read-string", args, 1)?;
    expect_max_args("read-string", args, 5)?;
    let prompt = args[0];
    if let Some(initial) = args.get(1) {
        expect_initial_input_stringish(initial)?;
    }

    match runtime.minibuffer_input_source() {
        MinibufferInputSource::CommandLoop => Ok(None),
        MinibufferInputSource::StandardInput => {
            barf_if_interaction_inhibited(runtime)?;
            let prompt_str = expect_lisp_string(&prompt)?;
            let prompt_utf8 = crate::emacs_core::emacs_char::to_utf8_lossy(prompt_str.as_bytes());
            let default = args.get(3).copied().unwrap_or(Value::NIL);
            let val = read_from_stdin_noninteractive(runtime, &prompt_utf8)?;
            Ok(Some(apply_empty_string_default(val, default)))
        }
    }
}

pub(crate) fn finish_read_string_with_minibuffer(
    args: &[Value],
    mut read_from_minibuffer: impl FnMut(&[Value]) -> EvalResult,
) -> EvalResult {
    let prompt = args[0];

    // (read-from-minibuffer PROMPT INITIAL nil nil HIST DEFAULT INHERIT-INPUT-METHOD)
    let initial = args.get(1).copied().unwrap_or(Value::NIL);
    let history = args.get(2).copied().unwrap_or(Value::NIL);
    let default = args.get(3).copied().unwrap_or(Value::NIL);
    let inherit = args.get(4).copied().unwrap_or(Value::NIL);

    let minibuffer_args = [
        prompt,
        initial,
        Value::NIL,
        Value::NIL,
        history,
        default,
        inherit,
    ];
    let val = read_from_minibuffer(&minibuffer_args)?;
    Ok(apply_empty_string_default(val, default))
}

// ---------------------------------------------------------------------------
// 7. read-number -- NOT here
// ---------------------------------------------------------------------------
//
// `read-number' is `(defun read-number (prompt &optional default hist) ...)'
// at lisp/subr.el:3725, over `read-from-minibuffer'.  GNU has no C version,
// and the one place C reaches it -- the `n' and `N' interactive code letters
// -- goes through the FUNCTION CELL: `calln (Qread_number, callint_message)',
// src/callint.c:645.  `interactive.rs' does the same
// (`read_number_through_the_function_cell'), so nothing in Rust needs a
// `read-number' of its own (DIVERGENCES.md 152).

// ---------------------------------------------------------------------------
// 8. completing-read
// ---------------------------------------------------------------------------

const COMPLETING_READ_MAX_ARGS: usize = 8;

/// `(completing-read PROMPT COLLECTION &optional PREDICATE REQUIRE-MATCH
///                    INITIAL-INPUT HIST DEF INHERIT-INPUT-METHOD)`
///
/// Read a string from the minibuffer with completion.
/// In interactive mode, delegates to read-from-minibuffer with
/// minibuffer-local-completion-map (or minibuffer-local-must-match-map
/// if REQUIRE-MATCH is non-nil).
pub(crate) fn builtin_completing_read(eval: &mut Context, args: &[Value]) -> EvalResult {
    validate_completing_read_arity(&args)?;
    if let Some(function) = completing_read_function_value(eval) {
        return eval.apply(function, completing_read_function_args(args));
    }

    if let Some(result) = builtin_completing_read_in_runtime(eval, &args)? {
        return Ok(result);
    }
    finish_completing_read_in_eval(eval, &args)
}

pub(crate) fn finish_completing_read_in_eval(eval: &mut Context, args: &[Value]) -> EvalResult {
    let minibuffer_args =
        completing_read_minibuffer_args(eval.variables(), eval.edit.buffers.current_buffer(), args);
    let collection = args[1];
    let predicate = args.get(2).copied().unwrap_or(Value::NIL);
    let require_match = args.get(3).copied().unwrap_or(Value::NIL);
    let original_buffer = eval
        .edit
        .buffers
        .current_buffer_id()
        .map(Value::make_buffer)
        .unwrap_or(Value::NIL);
    let completion_ignore_case = eval
        .eval_symbol("completion-ignore-case")
        .unwrap_or(Value::NIL);

    let default = args.get(6).copied().unwrap_or(Value::NIL);
    let val =
        finish_read_from_minibuffer_in_eval_with_setup(eval, &minibuffer_args, move |eval| {
            install_completing_read_minibuffer_locals(
                eval,
                collection,
                predicate,
                require_match,
                original_buffer,
                completion_ignore_case,
            );
            Ok(Value::NIL)
        })?;
    Ok(apply_empty_string_default(val, default))
}

pub(crate) fn builtin_completing_read_in_runtime(
    runtime: &mut Context,
    args: &[Value],
) -> Result<Option<Value>, Flow> {
    validate_completing_read_arity(args)?;
    let prompt = expect_lisp_string(&args[0])?;
    if let Some(initial) = args.get(4) {
        expect_completing_read_initial_input(initial)?;
    }

    match runtime.minibuffer_input_source() {
        MinibufferInputSource::CommandLoop => Ok(None),
        MinibufferInputSource::StandardInput => {
            barf_if_interaction_inhibited(runtime)?;
            // Batch/noninteractive: GNU's `Fcompleting_read` routes through
            // `read_minibuf` -> `read_minibuf_noninteractive` (minibuf.c), which
            // writes the prompt to stdout and reads the answer from stdin, exactly
            // like `read-from-minibuffer`.  Mirror that so the prompt is emitted
            // before the (likely) end-of-file signal on empty stdin.
            let prompt_utf8 = crate::emacs_core::emacs_char::to_utf8_lossy(prompt.as_bytes());
            let default = args.get(6).copied().unwrap_or(Value::NIL);
            let val = read_from_stdin_noninteractive(runtime, &prompt_utf8)?;
            Ok(Some(apply_empty_string_default(val, default)))
        }
    }
}

pub(crate) fn validate_completing_read_arity(args: &[Value]) -> Result<(), Flow> {
    expect_min_args("completing-read", args, 2)?;
    expect_max_args("completing-read", args, COMPLETING_READ_MAX_ARGS)?;
    Ok(())
}

fn completing_read_function_args(args: &[Value]) -> Vec<Value> {
    // GNU's fixed-arity Fcompleting_read receives nil for omitted optional
    // arguments, then calls completing-read-function with all eight values.
    // Keep that adapter interface stable even though Neomacs builtins receive
    // only the arguments supplied by the Lisp caller.
    let mut padded = Vec::with_capacity(COMPLETING_READ_MAX_ARGS);
    padded.extend_from_slice(args);
    padded.resize(COMPLETING_READ_MAX_ARGS, Value::NIL);
    padded
}

pub(crate) fn completing_read_function_value(eval: &Context) -> Option<Value> {
    eval.eval_symbol("completing-read-function")
        .ok()
        .filter(|function| !function.is_nil())
}

pub(crate) fn finish_read_from_minibuffer_in_vm_runtime(
    shared: &mut Context,
    args: &[Value],
) -> EvalResult {
    finish_read_from_minibuffer_in_vm_runtime_with_setup(shared, args, |_| Ok(Value::NIL))
}

/// Same-crate test route for the reader-session setup hook. The production
/// function stays private. Core's moved tests are in this crate, so this is
/// not a cross-crate visibility item.
#[cfg(test)]
pub(crate) fn finish_read_from_minibuffer_in_vm_runtime_with_setup_for_test(
    shared: &mut Context,
    args: &[Value],
    run_before_setup_hook: impl FnMut(&mut Context) -> EvalResult,
) -> EvalResult {
    finish_read_from_minibuffer_in_vm_runtime_with_setup(shared, args, run_before_setup_hook)
}

fn finish_read_from_minibuffer_in_vm_runtime_with_setup(
    shared: &mut Context,
    args: &[Value],
    run_before_setup_hook: impl FnMut(&mut Context) -> EvalResult,
) -> EvalResult {
    if let Some(result) = builtin_read_from_minibuffer_in_runtime(shared, args)? {
        return Ok(result);
    }

    finish_read_from_minibuffer_in_vm_runtime_interactive(shared, args, run_before_setup_hook)
}

fn finish_read_from_minibuffer_in_vm_runtime_interactive(
    shared: &mut Context,
    args: &[Value],
    mut run_before_setup_hook: impl FnMut(&mut Context) -> EvalResult,
) -> EvalResult {
    // `read-string`, `completing-read` and `yes-or-no-p` reach the command-loop
    // minibuffer here without `builtin_read_from_minibuffer_in_runtime`'s check.
    barf_if_interaction_inhibited(shared)?;
    let prompt = expect_lisp_string(&args[0])?;
    let prompt_display = crate::emacs_core::emacs_char::to_utf8_lossy(prompt.as_bytes());
    let initial_input = reader_initial_contents(args.get(1))?;
    let keymap_arg = args.get(2).copied().unwrap_or(Value::NIL);
    let read_arg = args.get(3).copied().unwrap_or(Value::NIL);
    let history_spec = minibuffer_history_spec(args.get(4));
    let default_val = args.get(5).copied().unwrap_or(Value::NIL);
    let inherit_input_method = args.get(6).is_some_and(|value| value.is_truthy());

    let result = shared.with_unwind_scope(|shared| {
        // Root every Lisp argument through both lifecycle unwind and the
        // post-unwind history/parser phase.  Native argument slices are not GC
        // roots by themselves.
        for root in args.iter().copied() {
            shared.push_specpdl_root(root);
        }

        // GNU `read_minibuf` binds `minibuffer-default` to DEFAULT for the whole
        // read (src/minibuf.c:591) and unwinds it afterwards.  Everything that
        // offers the default to the user reads the variable, not the argument:
        // `next-history-element`/`M-n`, `minibuffer-default-add-function`, and
        // packages that observe the live minibuffer from
        // `minibuffer-setup-hook`.  It is bound here, above the recursion and
        // entry checks, so no path through this read can skip it.
        shared.try_specbind(intern("minibuffer-default"), default_val)?;

        let restoration = MinibufferInvocationRestoration::capture(shared)?;
        let lifecycle_result = shared.with_unwind_scope(|shared| {
            // GNU registers minibuffer_unwind before configuration actions:
            // session teardown runs first, configurations next, and only then
            // the mini-window returns to its previous source buffer.
            let buffer_unwind = shared.record_native_unwind(
                crate::emacs_core::eval::NativeUnwindAction::MinibufferBuffer {
                    state: Box::new(MinibufferBufferUnwind::default()),
                },
            );
            restoration.record(shared);

            let recursive_policy = if shared.builtin_var_value_by_name("enable-recursive-minibuffers")
                .is_some_and(|value| value.is_truthy())
            {
                RecursiveMinibufferPolicy::Allow
            } else {
                RecursiveMinibufferPolicy::Reject
            };
        let depth_before_entry = shared.minibuffers().depth();
        let entry_permit = shared
            .minibuffers()
            .prepare_entry(recursive_policy)
            .map_err(MinibufferEntryRejection::into_flow)?;

    // GNU `read_minibuf' (src/minibuf.c:715-716): the read takes input only
    // from the minibuffer frame's keyboard until it ends.
    if let Some(mini_frame) = shared
        .frame_manager()
        .selected_frame()
        .map(|frame| {
            frame
                .minibuffer_window
                .and_then(|window| shared.frame_manager().find_window_frame_id(window))
                .unwrap_or(frame.id)
        })
    {
        shared.lock_input_to_single_kboard(
            crate::emacs_core::eval::SingleKboardScope::MinibufferRead(mini_frame),
        )?;
    }

    // Save state.  GNU read_minibuf saves Vcurrent_prefix_arg in
    // minibuf_save_list and restores it during read_minibuf_unwind;
    // minibuffer commands may clobber it while reading input.
    let saved_buffer_id = shared.edit.buffers.current_buffer().map(|b| b.id());
    let caller_allows_text_properties = minibuffer_text_properties_enabled_in_buffer(
        shared.variables(),
        &shared.edit.buffers,
        saved_buffer_id,
    );
    let saved_current_prefix_arg = shared.builtin_var_value_by_name("current-prefix-arg")
        .unwrap_or(Value::NIL);
    // GNU `read_minibuf` also saves `(this-command-keys-vector)` (minibuf.c:
    // 738-739) and `read_minibuf_unwind` restores it (minibuf.c:1144-1146) so
    // the invoking command's `this-command-keys` survives the minibuffer's own
    // command-loop reads. Byte-compiled callers (`query-replace-read-to`,
    // `register-read-with-preview`, …) reach the minibuffer through THIS VM
    // runtime path, so the save/restore must live here too — otherwise their
    // following `read-key` sees the minibuffer's terminating RET and fires its
    // idle-timer probe early.
    let saved_command_keys = shared.read_command_keys().to_vec();
    let saved_raw_command_keys = shared.read_raw_command_keys().to_vec();
    let saved_minibuffer_history_variable = shared.builtin_var_value_by_name("minibuffer-history-variable")
        .unwrap_or(Value::from_sym_id(intern("minibuffer-history")));
    let saved_minibuffer_history_position = shared.builtin_var_value_by_name("minibuffer-history-position")
        .unwrap_or(Value::NIL);
    // GNU `get_minibuffer` records `command_loop_level` for the depth it
    // hands out (`src/minibuf.c:1043`), before any hook can run.
    let command_loop_level = shared.command_loop_level();

    // `record-window-buffer`, the history watchers and the minibuffer's
    // setup below run Lisp, which may collect, before the session unwind
    // owns these saved values; GNU keeps them in `minibuf_save_list`, a Lisp
    // list, from the start (minibuf.c:725-740).
    for saved in [
        saved_current_prefix_arg,
        saved_minibuffer_history_variable,
        saved_minibuffer_history_position,
    ]
    .into_iter()
    .chain(saved_command_keys.iter().copied())
    .chain(saved_raw_command_keys.iter().copied())
    {
        shared.push_specpdl_root(saved);
    }

    // GNU `read_minibuf` (minibuf.c:692) calls `record-window-buffer` on
    // the chosen minibuffer window, through the function cell, before the
    // history and input-method steps and before the minibuffer buffer
    // exists, while that window still shows its previous buffer.
    if let Some(minibuffer_window) = shared
        .frame_manager()
        .selected_frame()
        .and_then(|frame| frame.minibuffer_window)
    {
        shared.apply(
            Value::symbol("record-window-buffer"),
            vec![Value::make_window(minibuffer_window.0)],
        )?;
    }


    // GNU read_minibuf initializes an unbound requested history in the
    // caller's runtime environment before switching to the minibuffer and
    // before any mode/setup hook can inspect it (minibuf.c:765-772).
    initialize_unbound_minibuffer_history(shared, history_spec)?;

    // GNU `read_minibuf` (minibuf.c:772-777): `current-input-method` is
    // buffer-local, so with INHERIT-INPUT-METHOD it is read here, in the
    // caller's buffer, after the history is initialized (whose watchers may
    // change it) and before the switch to the minibuffer.
    let input_method = if inherit_input_method {
        shared.visible_variable_value_or_nil("current-input-method")
    } else {
        Value::NIL
    };
    shared.push_specpdl_root(input_method);

    // GNU `read_minibuf` captures the caller's directory before switching to
    // *Minibuf-N*, then installs it after minibuffer-mode has reset locals.
    let ambient_directory = minibuffer_ambient_directory_in_state(&shared.edit.buffers);

    let minibuf_depth = entry_permit.depth();
    let minibuffer =
        acquire_minibuffer_in_state(shared, entry_permit.minibuffer_depth());
    let minibuf_id = minibuffer.buffer();

    let active_window_state = activate_minibuffer_window(shared, minibuf_id, entry_permit.level());
    match shared.native_unwind_action_mut(buffer_unwind) {
        Some(crate::emacs_core::eval::NativeUnwindAction::MinibufferBuffer { state }) => {
            state.set_saved(active_window_state);
        }
        other => debug_assert!(false, "minibuffer buffer unwind disappeared: {other:?}"),
    }
    if active_window_state.is_none() {
        let _ = shared.select_current_buffer(minibuf_id, crate::emacs_core::eval::BufferRecording::Recorded);
    }
    let session_unwind = MinibufferSessionUnwind::new(
        minibuf_id,
        depth_before_entry,
        active_window_state,
        saved_buffer_id,
        saved_current_prefix_arg,
        saved_minibuffer_history_variable,
        saved_minibuffer_history_position,
        saved_command_keys,
        saved_raw_command_keys,
    );
    let session_token = shared.record_native_unwind(
        crate::emacs_core::eval::NativeUnwindAction::MinibufferSession {
            state: Box::new(session_unwind),
        },
    );
    crate::emacs_core::frame::sync_gui_frame_focus_redirects(shared)?;
    if let Some(active_window_state) = active_window_state {
        record_active_minibuffer_selection(shared, active_window_state, minibuf_id)?;
    }
    shared.store_variable_by_name("minibuffer-history-variable", history_spec.variable_value);
    shared.store_variable_by_name("minibuffer-history-position", history_spec.position);
    run_minibuffer_mode_if_bound(shared, "minibuffer-mode")?;
    install_minibuffer_ambient_directory_in_state(
        &mut shared.edit.buffers,
        minibuf_id,
        ambient_directory,
    );

    let prompt_properties = shared.builtin_var_value_by_name("minibuffer-prompt-properties")
        .unwrap_or(Value::NIL);
    let mini_source_before = shared.edit.buffers.get(minibuf_id).map(|buffer| {
        (buffer.chars_modified_tick(), buffer.props_modified_tick())
    });
    let mut buffer_view = shared.buffer_manager_view_mut();
    super::install_minibuffer_buffer_contents(
        &mut buffer_view,
        minibuf_id,
        &prompt,
        initial_input.as_ref(),
        prompt_properties,
    );
    if shared
        .edit
        .buffers
        .get(minibuf_id)
        .map(|buffer| (buffer.chars_modified_tick(), buffer.props_modified_tick()))
        != mini_source_before
    {
        shared.gnu_mark_buffer_redisplay(minibuf_id);
    }
    tracing::debug!(
        "read-from-minibuffer: prompt={:?} minibuf_id={:?} current_buffer={:?} active_window={:?} selected_window={:?}",
        prompt_display,
        minibuf_id,
        shared.edit.buffers.current_buffer_id(),
        shared.active_minibuffer_window(),
        shared
            .frame_manager()
            .selected_frame()
            .map(|frame| frame.selected_window)
    );

    shared.minibuffers_mut().enter_with_permit(
        entry_permit,
        minibuffer,
        command_loop_level,
        &prompt,
        initial_input.as_ref(),
        history_spec.history_name,
    );

    // GNU `read_minibuf` (minibuf.c:822-823) resets ` *Minibuf-0*`, the
    // buffer every inactive mini-window shows, with
    // `set_minibuffer_mode (empty_minibuf, 0)` on each read.  It runs once
    // the new level is entered, so `(minibuffer-depth)` there is the new
    // depth, as in GNU.
    if let Some(empty_minibuffer) = shared
        .edit
        .buffers
        .minibuffer_at(crate::buffer::MinibufferDepth::new(0))
        .map(|minibuffer| minibuffer.buffer())
    {
        set_inactive_minibuffer_mode(shared, empty_minibuffer)?;
    }

    // GNU `read_minibuf' clears the echo area HERE -- `clear_message (1, 1)'
    // at src/minibuf.c:894, after the prompt and any initial input are in the
    // buffer and immediately before `bset_keymap (current_buffer, map)'
    // (src/minibuf.c:895) and `run_hook (Qminibuffer_setup_hook)'
    // (src/minibuf.c:900). Entry, not exit: by the time any Lisp in the session
    // runs, `current-message' is already nil, which is what a
    // `minibuffer-setup-hook' function reading it observes.
    //
    // Only on this interactive path. GNU's batch arm returns from
    // `read_minibuf_noninteractive' at src/minibuf.c:649-655, long before the
    // clear.
    let _ = shared.clear_echo_area_message_with_hook(false)?;

    let minibuf_keymap = if !keymap_arg.is_nil() {
        keymap_arg
    } else {
        shared.builtin_var_value_by_name("minibuffer-local-map")
            .unwrap_or(Value::NIL)
    };
    let _ = shared.edit.buffers.set_current_local_map(minibuf_keymap);
    shared.store_variable_by_name("minibuffer-prompt", Value::heap_string(prompt.clone()));
    shared.store_variable_by_name("minibuffer-depth", Value::fixnum(minibuf_depth as i64));
    // GNU minibuf.c:897-899: turn on the inherited input method, through
    // the function cell, after the keymap and before `minibuffer-setup-hook`.
    if input_method.is_string() && shared.obarray().fboundp("activate-input-method") {
        shared.apply(Value::symbol("activate-input-method"), vec![input_method])?;
    }
    run_before_setup_hook(shared)?;
    shared.run_hook_if_bound("minibuffer-setup-hook")?;

    let command_outcome =
        MinibufferCommandOutcome::from_recursive_edit(shared.minibuffer_command_loop_inner());
    match shared.native_unwind_action_mut(session_token) {
        Some(crate::emacs_core::eval::NativeUnwindAction::MinibufferSession { state }) => {
            state.set_disposition(command_outcome.disposition());
        }
        other => {
            debug_assert!(false, "minibuffer unwind action disappeared: {other:?}");
        }
    }

    match command_outcome {
        MinibufferCommandOutcome::Accepted => {
            let _ = shared.select_current_buffer(minibuf_id, crate::emacs_core::eval::BufferRecording::Unrecorded);
            let preserve_text_properties = caller_allows_text_properties
                || minibuffer_text_properties_enabled_in_buffer(
                    shared.variables(),
                    &shared.edit.buffers,
                    Some(minibuf_id),
                );
            let contents = Value::heap_string(super::minibuffer_contents_lisp_string_in_state(
                shared.variables(),
                &shared.edit.buffers,
                preserve_text_properties,
            )?);
            // GNU sets `last_minibuf_string` here, before the read's
            // unwind runs the exit hooks (src/minibuf.c:937-944).
            shared.record_accepted_minibuffer_string(contents);
            Ok(contents)
        }
        MinibufferCommandOutcome::Aborted(flow) => Err(flow),
    }
        });

        // This is deliberately between the inner lifecycle scope and history:
        // GNU restores both configurations, then reselects the caller, then
        // calls `add-to-history` in the restored buffer-local environment.
        let redirect_result = restoration.select_calling_frame(shared);
        // `with_unwind_scope` roots the tagged result while exit hooks and
        // window restoration allocate, so string properties cannot retain
        // otherwise-unreachable Lisp objects through an untraced Rust value.
        let result_value = lifecycle_result?;
        redirect_result?;
        // `add-to-history` runs Lisp, and a nested read there would replace
        // `last_minibuf_string`, so the result keeps its own root until it
        // is returned.
        let roots = shared.save_specpdl_roots();
        shared.push_specpdl_root(result_value);
        // GNU minibuf.c:973-974 records the result object itself (or the
        // default it fell back to) for any history variable, `t` included.
        let history = if history_add_new_input_enabled(
            shared.variables(),
            shared.edit.buffers.current_buffer(),
        )
            && let Some(history_entry) = minibuffer_history_string(result_value, default_val)
        {
            add_minibuffer_history_after_unwind(shared, history_spec, history_entry).map(drop)
        } else {
            Ok(())
        };
        let finished = history.and_then(|()| {
            if read_arg.is_nil() {
                // GNU returns the string object it recorded in
                // `last_minibuf_string` (src/minibuf.c:979).
                Ok(result_value)
            } else {
                // GNU parses that same object after `add-to-history`
                // (minibuf.c:973-978), so the text is taken only now: a
                // history function that changed the string changes what
                // is read.
                let result_text = result_value
                    .as_lisp_string()
                    .expect("an accepted minibuffer command must return its contents")
                    .clone();
                finish_minibuffer_result_after_unwind(shared, result_text, read_arg, default_val)
            }
        });
        shared.restore_specpdl_roots(roots);
        finished
    });
    if result.is_ok() {
        shared.note_interactive_minibuffer_read();
    }
    result
}

pub(crate) fn finish_completing_read_in_vm_runtime(
    shared: &mut Context,
    args: &[Value],
) -> EvalResult {
    if let Some(result) = builtin_completing_read_in_runtime(shared, args)? {
        return Ok(result);
    }
    let minibuffer_args = completing_read_minibuffer_args(
        shared.variables(),
        shared.edit.buffers.current_buffer(),
        args,
    );
    let collection = args[1];
    let predicate = args.get(2).copied().unwrap_or(Value::NIL);
    let require_match = args.get(3).copied().unwrap_or(Value::NIL);
    let original_buffer = shared
        .edit
        .buffers
        .current_buffer_id()
        .map(Value::make_buffer)
        .unwrap_or(Value::NIL);
    let completion_ignore_case = shared
        .eval_symbol("completion-ignore-case")
        .unwrap_or(Value::NIL);

    finish_read_from_minibuffer_in_vm_runtime_with_setup(shared, &minibuffer_args, move |shared| {
        install_completing_read_minibuffer_locals(
            shared,
            collection,
            predicate,
            require_match,
            original_buffer,
            completion_ignore_case,
        );
        Ok(Value::NIL)
    })
}

/// Map the `REQUIRE-MATCH` argument of `completing-read` to the value
/// stored in `minibuffer-completion-confirm`.
///
/// GNU semantics:
///   nil        → nil
///   t          → nil
///   confirm    → confirm
///   confirm-after-completion → confirm-after-completion
///   function / other non-t, non-nil → unchanged
pub(crate) fn completion_confirm_from_require_match(require_match: Value) -> Value {
    match RequireMatchSymbol::from_lisp_value(require_match) {
        Some(RequireMatchSymbol::T) => Value::NIL,
        Some(RequireMatchSymbol::Confirm | RequireMatchSymbol::ConfirmAfterCompletion) => {
            require_match
        }
        None if require_match.is_nil() => Value::NIL,
        None => require_match,
    }
}

fn install_completing_read_minibuffer_locals(
    eval: &mut Context,
    collection: Value,
    predicate: Value,
    require_match: Value,
    original_buffer: Value,
    completion_ignore_case: Value,
) {
    let Some(current_id) = eval.edit.buffers.current_buffer_id() else {
        return;
    };
    for (name, value) in [
        ("minibuffer-completion-table", collection),
        ("minibuffer-completion-predicate", predicate),
        (
            "minibuffer-completion-confirm",
            completion_confirm_from_require_match(require_match),
        ),
        ("minibuffer--require-match", require_match),
        ("minibuffer--original-buffer", original_buffer),
        ("completion-ignore-case", completion_ignore_case),
    ] {
        let _ = eval.set_buffer_local_binding_by_id(current_id, intern(name), value);
    }
}

pub(crate) fn completing_read_minibuffer_args(
    vars: VariableView<'_>,
    buf: Option<&crate::buffer::Buffer>,
    args: &[Value],
) -> [Value; 7] {
    let prompt = args[0];
    let require_match = args.get(3).copied().unwrap_or(Value::NIL);
    let initial_input = args.get(4).copied().unwrap_or(Value::NIL);
    let hist = args.get(5).copied().unwrap_or(Value::NIL);
    let default_val = args.get(6).copied().unwrap_or(Value::NIL);
    let inherit = args.get(7).copied().unwrap_or(Value::NIL);

    let keymap = if !require_match.is_nil() {
        vars.value_in_buffer(buf, intern("minibuffer-local-must-match-map"))
            .unwrap_or(Value::NIL)
    } else {
        vars.value_in_buffer(buf, intern("minibuffer-local-completion-map"))
            .unwrap_or(Value::NIL)
    };

    [
        prompt,
        initial_input,
        keymap,
        Value::NIL,
        hist,
        default_val,
        inherit,
    ]
}

/// `(yes-or-no-p PROMPT)`
///
/// Ask user a yes-or-no question requiring "yes" or "no" typed in full.
/// In interactive mode, uses read-from-minibuffer.
/// In batch mode, signals end-of-file.
pub(crate) fn builtin_yes_or_no_p(eval: &mut Context, args: &[Value]) -> EvalResult {
    validate_yes_or_no_p_args(&args)?;
    if let Some(result) = yes_or_no_p_dialog_result(eval, &args)? {
        return Ok(result);
    }
    if yes_or_no_p_use_short_answers(eval) {
        return eval.apply(Value::symbol("y-or-n-p"), args);
    }
    if let Some(result) = builtin_yes_or_no_p_in_runtime(eval, &args)? {
        return Ok(result);
    }
    finish_yes_or_no_p_in_eval(eval, &args)
}

pub(crate) fn finish_yes_or_no_p_in_eval(eval: &mut Context, args: &[Value]) -> EvalResult {
    // GNU `Fyes_or_no_p` dynamically binds `real-this-command` around the
    // recursive minibuffer (src/fns.c).  The minibuffer command loop is
    // allowed to assign this variable while it dispatches self-insert and
    // `exit-minibuffer`, but those assignments belong to the nested command
    // context.  Keeping the boundary in the specpdl means every return path --
    // success, quit, signal, or future retry error -- restores the caller.
    let specpdl_count = eval.specpdl().len();
    let caller = eval.eval_symbol("real-this-command").unwrap_or(Value::NIL);
    eval.try_specbind_or_unwind_to(specpdl_count, intern("real-this-command"), caller)?;
    let result = finish_yes_or_no_p_with_minibuffer(args, |minibuffer_args| {
        finish_read_from_minibuffer_in_eval(eval, minibuffer_args)
    });
    eval.unbind_to_with_result(specpdl_count, result)
}

pub(crate) fn finish_yes_or_no_p_with_minibuffer(
    args: &[Value],
    mut read_from_minibuffer: impl FnMut(&[Value]) -> EvalResult,
) -> EvalResult {
    let prompt_ls = if args[0].is_string() {
        args[0].as_lisp_string().expect("checked string").clone()
    } else {
        crate::heap_types::LispString::from_unibyte(Vec::new())
    };
    // Build the prompt exactly like GNU `Fyes_or_no_p` (fns.c): append
    // `yes-or-no-prompt` ("(yes or no) "), preceded by a single space only when
    // the prompt does not already end in whitespace.
    let ends_in_blank = prompt_ls
        .as_bytes()
        .last()
        .is_some_and(|&b| b == b' ' || b == b'\t');
    let suffix: &[u8] = if ends_in_blank {
        b"(yes or no) "
    } else {
        b" (yes or no) "
    };
    let full_prompt = prompt_ls.concat(&crate::heap_types::LispString::from_unibyte(
        suffix.to_vec(),
    ));
    loop {
        let result = read_from_minibuffer(&[Value::heap_string(full_prompt.clone())])?;
        if result.is_string() {
            let answer = result.as_lisp_string().expect("checked string");
            // The valid answers are ASCII ("yes"/"no"); decode lossily to compare.
            match crate::emacs_core::emacs_char::to_utf8_lossy(answer.as_bytes()).trim() {
                "yes" => return Ok(Value::T),
                "no" => return Ok(Value::NIL),
                _ => continue,
            }
        }
    }
}

pub(crate) fn builtin_yes_or_no_p_in_runtime(
    runtime: &mut Context,
    args: &[Value],
) -> Result<Option<Value>, Flow> {
    validate_yes_or_no_p_args(args)?;

    match runtime.minibuffer_input_source() {
        MinibufferInputSource::CommandLoop => Ok(None),
        MinibufferInputSource::StandardInput => {
            barf_if_interaction_inhibited(runtime)?;
            // Batch/noninteractive: GNU's `read_minibuf_noninteractive` (minibuf.c)
            // writes the prompt to stdout and reads the answer from stdin. Mirror
            // that — including the yes/no re-prompt loop — instead of failing before
            // the prompt is ever shown, so batch `yes-or-no-p` emits the prompt
            // exactly like GNU (and still signals end-of-file on empty stdin).
            finish_yes_or_no_p_with_minibuffer(args, |minibuffer_args| {
                let prompt = minibuffer_args[0]
                    .as_lisp_string()
                    .expect("yes-or-no-p minibuffer prompt is a string");
                let prompt_utf8 = crate::emacs_core::emacs_char::to_utf8_lossy(prompt.as_bytes());
                read_from_stdin_noninteractive(runtime, &prompt_utf8)
            })
            .map(Some)
        }
    }
}

fn validate_yes_or_no_p_args(args: &[Value]) -> Result<(), Flow> {
    expect_args("yes-or-no-p", args, 1)?;
    if !args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    }
    Ok(())
}

fn yes_or_no_p_dialog_result(eval: &mut Context, args: &[Value]) -> Result<Option<Value>, Flow> {
    if !yes_or_no_p_should_use_dialog(eval) {
        return Ok(None);
    }
    let menu = Value::cons(
        args[0],
        Value::list(vec![
            Value::cons(Value::string("Yes"), Value::T),
            Value::cons(Value::string("No"), Value::NIL),
        ]),
    );
    crate::emacs_core::display::builtin_x_popup_dialog(eval, &[Value::T, menu, Value::NIL])
        .map(Some)
}

fn yes_or_no_p_use_short_answers(eval: &Context) -> bool {
    eval.builtin_var_value_by_name("use-short-answers")
        .is_some_and(|v| v.is_truthy())
}

fn yes_or_no_p_should_use_dialog(runtime: &impl KeyboardInputRuntime) -> bool {
    let last_input_event = runtime.symbol_value_or_nil("last-input-event");
    if last_input_event.is_nil() || !runtime.symbol_value_or_nil("use-dialog-box").is_truthy() {
        return false;
    }

    let last_nonmenu_event = runtime.symbol_value_or_nil("last-nonmenu-event");
    let from_tty_menu = runtime.symbol_value_or_nil("from--tty-menu-p");
    last_nonmenu_event.is_cons()
        || (last_nonmenu_event.is_nil() && last_input_event.is_cons())
        || (from_tty_menu.is_truthy() && from_tty_menu.as_bare_symbol_name() != Some("unbound"))
}

/// `(read-coding-system PROMPT &optional DEFAULT-CODING-SYSTEM)`
///
/// Faithful port of GNU's `Fread_coding_system` (src/coding.c): binds
/// `completion-ignore-case' to t and delegates to `completing-read', then
/// interns the (non-empty) result.  In batch mode `completing-read' writes the
/// prompt to stdout and signals `end-of-file' on empty stdin, matching GNU.
pub(crate) fn builtin_read_coding_system(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("read-coding-system", &args, 1)?;
    expect_max_args("read-coding-system", &args, 2)?;
    if !args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    }
    read_coding_system_via_completing_read(eval, &args, false)
}

/// `(read-non-nil-coding-system PROMPT)`
///
/// Like `read-coding-system' but rejects null input.  GNU loops in Lisp until a
/// non-empty coding system is read; in batch mode the underlying
/// `completing-read' signals `end-of-file' before any such check.
pub(crate) fn builtin_read_non_nil_coding_system(eval: &mut Context, args: &[Value]) -> EvalResult {
    if args.len() != 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("read-non-nil-coding-system"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    if !args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    }
    read_coding_system_via_completing_read(eval, &args, true)
}

/// Shared body for `read-coding-system` / `read-non-nil-coding-system`.
fn read_coding_system_via_completing_read(
    eval: &mut Context,
    args: &[Value],
    require_match: bool,
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    // GNU passes the symbol-name string of a symbolic DEFAULT-CODING-SYSTEM.
    let default = match args.get(1).copied() {
        Some(value) if value.is_symbol(symbol_mode) && !value.is_nil() => Value::string(
            resolve_sym(value.as_symbol_id(symbol_mode).expect("checked symbol")),
        ),
        Some(value) => value,
        None => Value::NIL,
    };
    let collection = eval
        .eval_symbol("coding-system-alist")
        .unwrap_or(Value::NIL);
    // GNU's `Fread_coding_system` always passes REQUIRE-MATCH = t.
    let _ = require_match;
    let completing_args = vec![
        args[0],
        collection,
        Value::NIL,
        Value::T,
        Value::NIL,
        Value::symbol("coding-system-history"),
        default,
    ];
    // GNU `specbind`s `completion-ignore-case` to t around the call; use the
    // specpdl so the binding is unwound even when `completing-read' signals
    // (e.g. end-of-file on empty stdin in batch mode).
    let count = eval.specpdl().len();
    eval.try_specbind_or_unwind_to(count, intern("completion-ignore-case"), Value::T)?;
    let val = builtin_completing_read(eval, &completing_args);
    let val = eval.unbind_to_with_result(count, val)?;
    let Some(name) = eval.lisp_string(val) else {
        return Ok(Value::NIL);
    };
    if name.schars() == 0 {
        return Ok(Value::NIL);
    }
    Ok(Value::from_sym_id(intern(
        (crate::emacs_core::emacs_char::to_utf8_lossy(name.as_bytes())).as_ref(),
    )))
}

#[cfg(test)]
mod ascii_fixnum_fast_path_tests {
    use super::*;
    use crate::buffer::{BufferId, BufferManager};

    fn make_buffer(content: &str) -> (BufferManager, BufferId) {
        crate::test_utils::init_test_tracing();
        let mut mgr = BufferManager::new();
        let id = mgr.create_buffer(" *read-test*");
        let buf = mgr.get_mut(id).expect("buffer created");
        buf.insert(content);
        buf.goto_emacs_byte_pos(EmacsBytePos::ZERO);
        (mgr, id)
    }

    #[test]
    fn reads_unsigned_ascii_fixnums_and_stops_at_delimiter() {
        for (input, expected_val, expected_next) in [
            ("42 rest", 42, 2),
            ("   \t\n0)", 0, 6),
            ("999999999999999999;", 999_999_999_999_999_999, 18),
            ("  00123", 123, 7),
            ("7[x]", 7, 1),
            ("8\"s\"", 8, 1),
        ] {
            let (mgr, id) = make_buffer(input);
            let buf = mgr.get(id).expect("buffer exists");
            let got = try_read_ascii_fixnum_from_buffer(
                buf,
                EmacsBytePos::ZERO,
                buf.accessible_emacs_byte_region().end(),
            );
            assert_eq!(
                got,
                BufferReadFastOutcome::Fixnum {
                    value: expected_val,
                    next_pos: EmacsBytePos::new(expected_next),
                },
                "input={input:?}"
            );
        }
    }

    #[test]
    fn falls_back_on_ambiguous_or_overflow_tokens() {
        for input in [
            "",
            "   \t\n",
            "-42 ",
            "+42 ",
            "42. ",
            "42.5 ",
            "1e5 ",
            "123foo ",
            "123\\ ",
            "1000000000000000000 ", // 19 digits -> fallback
            "; 42\n42 ",
            "#x10 ",
        ] {
            let (mgr, id) = make_buffer(input);
            let buf = mgr.get(id).expect("buffer exists");
            let got = try_read_ascii_fixnum_from_buffer(
                buf,
                EmacsBytePos::ZERO,
                buf.accessible_emacs_byte_region().end(),
            );
            assert_eq!(got, BufferReadFastOutcome::Fallback, "input={input:?}");
        }
    }

    #[test]
    fn handles_digits_crossing_buffer_gap() {
        let (mut mgr, id) = make_buffer("  123789 next");
        let buf = mgr.get_mut(id).expect("buffer exists");
        // Insert in the middle of the digits so the buffer gap splits the token.
        buf.goto_emacs_byte_pos(EmacsBytePos::new(5));
        buf.insert("456");
        let got = try_read_ascii_fixnum_from_buffer(
            buf,
            EmacsBytePos::ZERO,
            buf.accessible_emacs_byte_region().end(),
        );
        assert_eq!(
            got,
            BufferReadFastOutcome::Fixnum {
                value: 123_456_789,
                next_pos: EmacsBytePos::new(11),
            }
        );
    }
}
