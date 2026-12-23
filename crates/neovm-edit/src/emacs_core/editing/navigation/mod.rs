//! Buffer navigation, line operations, and mark/region management builtins.
//!
//! Functions here take borrowed `&[Value]` slices or direct typed `Value`
//! arguments and are registered through `SubrSpec::fixed*` / `SubrSpec::variadic`.

use super::textprop::{
    buffer_overlay_property_at_byte_pos, buffer_point_motion_hooks_skipped,
    lookup_buffer_text_property, point_motion_property_symbols,
};
use crate::buffer::syntax_class::{SyntaxClass, SyntaxTableView};
use crate::buffer::{
    AccessibleEmacsByteRange, BufferLispPos, BufferManager, CharPos0, EmacsByteLen, EmacsBytePos,
    EmacsByteRange, LispCharPos1,
};
use crate::emacs_core::edit_host::{EditHost, EditVariableRead};
use malachite::integer::Integer;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_fixnum, expect_max_args, expect_min_args};
use neovm_value::value::{Value, ValueKind, VecLikeType};
use num_enum::{IntoPrimitive, TryFromPrimitive};

// ---------------------------------------------------------------------------
// Argument helpers (duplicated from builtins.rs — they are not `pub`)
// ---------------------------------------------------------------------------

// GNU validates the COUNT argument of these motion commands with
// `CHECK_FIXNUM` (see `move_point` and `Fbeginning_of_line`/`Fend_of_line`
// in src/cmds.c), which signals `(wrong-type-argument fixnump …)` — a fixnum
// check, not a position/marker check. Markers and bignums are rejected.

#[derive(Clone, Copy)]
struct LineCountArg {
    original: Value,
    count: i64,
    excessive: bool,
}

fn bignum_line_count(value: &Value) -> i64 {
    let n = value.as_bignum().expect("bignum kind");
    if n >= &Integer::from(0) {
        Value::MOST_POSITIVE_FIXNUM
    } else {
        Value::MOST_NEGATIVE_FIXNUM
    }
}

fn line_count_arg(value: &Value) -> Result<LineCountArg, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(LineCountArg {
            original: *value,
            count: n,
            excessive: false,
        }),
        ValueKind::Veclike(VecLikeType::Bignum) => Ok(LineCountArg {
            original: *value,
            count: bignum_line_count(value),
            excessive: true,
        }),
        // GNU `bol`/`eol` (editfns.c) run the N (line-count) argument through
        // `CHECK_INTEGER`, which signals `integerp` — not `integer-or-marker-p`.
        // N is a line count, never a buffer position, so markers are not valid.
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        )),
    }
}

fn optional_line_count_arg(args: &[Value], default: i64) -> Result<LineCountArg, Flow> {
    if args.is_empty() || args[0].is_nil() {
        Ok(LineCountArg {
            original: Value::fixnum(default),
            count: default,
            excessive: false,
        })
    } else {
        line_count_arg(&args[0])
    }
}

#[doc(hidden)]
pub fn line_beginning_scan_count_arg(args: &[Value]) -> Result<i64, Flow> {
    if args.is_empty() || args[0].is_nil() {
        Ok(0)
    } else {
        Ok(line_count_arg(&args[0])?.count.saturating_sub(1))
    }
}

#[doc(hidden)]
pub fn line_end_scan_count_arg(args: &[Value]) -> Result<i64, Flow> {
    if args.is_empty() || args[0].is_nil() {
        Ok(1)
    } else {
        Ok(line_count_arg(&args[0])?.count)
    }
}

fn line_count_result(arg: LineCountArg, shortage: i64) -> Value {
    if !arg.excessive {
        return Value::make_int(shortage);
    }

    let adjustment = shortage - arg.count;
    if let Some(big) = arg.original.as_bignum() {
        return Value::make_integer(big.clone() + Integer::from(adjustment));
    }
    Value::make_int(shortage)
}

/// Get a no-current-buffer signal flow.
fn no_buffer() -> Flow {
    signal("error", vec![Value::string("No current buffer")])
}

fn current_buffer_in_manager(buffers: &BufferManager) -> Result<&crate::buffer::Buffer, Flow> {
    buffers.current_buffer().ok_or_else(no_buffer)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Convert a 1-based Emacs char position to a 0-based byte position in the
/// current buffer.  Clamps to valid range.
fn char_pos_to_byte(buf: &crate::buffer::Buffer, pos: LispCharPos1) -> EmacsBytePos {
    buf.lisp_pos_to_emacs_byte_pos(pos)
}

/// Convert a 0-based byte position to a 1-based Emacs char position.
fn byte_to_char_pos(buf: &crate::buffer::Buffer, byte_pos: EmacsBytePos) -> i64 {
    buf.emacs_byte_pos_to_lisp_char_pos(byte_pos).as_i64()
}

fn skip_chars_limit_byte(
    buffers: &BufferManager,
    buf: &crate::buffer::Buffer,
    value: Option<&Value>,
    default: EmacsBytePos,
) -> Result<EmacsBytePos, Flow> {
    let Some(value) = value else {
        return Ok(default);
    };
    if value.is_nil() {
        return Ok(default);
    }
    let pos = super::position::fix_position_with_buffers(buffers, value)?;
    Ok(char_pos_to_byte(buf, LispCharPos1::new(pos)))
}

fn clamp_byte_to_accessible(buf: &crate::buffer::Buffer, byte_pos: EmacsBytePos) -> EmacsBytePos {
    buf.accessible_emacs_byte_region().clamp(byte_pos)
}

/// Count newlines in the Emacs-byte range [start, end).
fn count_newlines(buf: &crate::buffer::Buffer, start: EmacsBytePos, end: EmacsBytePos) -> usize {
    buf.count_newlines_emacs_byte(start, end.max(start))
}

/// Like `move_by_lines` but confined to the narrowed region `[begv, zv)`.
/// Newlines are found by scanning the buffer in place (no whole-buffer copy),
/// mirroring GNU `scan_newline` (search.c).
fn move_by_lines_narrowed(
    buf: &crate::buffer::Buffer,
    byte_pos: usize,
    n: i64,
    begv: usize,
    zv: usize,
) -> (usize, i64) {
    let mut pos = byte_pos.clamp(begv, zv);
    let mut moved: i64 = 0;
    if n >= 0 {
        if n == 0 {
            return (line_beginning_byte_narrowed(buf, pos, begv), 0);
        }
        // One traversal for all N lines. Asking for the next newline N times
        // re-entered the rope to find its starting chunk on every line; GNU's
        // `Fforward_line` reaches the Nth newline with a single `scan_buffer`.
        let (end, crossed) =
            buf.nth_newline_emacs_byte(EmacsBytePos::new(pos), EmacsBytePos::new(zv), n as usize);
        moved = crossed as i64;
        // Short of N means the range ran out: GNU leaves point at ZV.
        pos = if crossed as i64 == n { end.get() } else { zv };
    } else {
        // Many lines back: the text line index answers in one descent.
        if let Some((start, lines)) = buf.lines_backward_emacs_byte(
            EmacsBytePos::new(pos),
            EmacsBytePos::new(begv),
            n.unsigned_abs() as usize,
        ) {
            return (start.get(), -(lines as i64));
        }
        for _ in 0..(-n) {
            let bol = line_beginning_byte_narrowed(buf, pos, begv);
            if bol <= begv {
                pos = begv;
                break;
            }
            pos = line_beginning_byte_narrowed(buf, bol - 1, begv);
            moved -= 1;
        }
    }
    (pos, moved)
}

/// Find the beginning of the line containing `byte_pos`, but not before `begv`.
fn line_beginning_byte_narrowed(
    buf: &crate::buffer::Buffer,
    byte_pos: usize,
    begv: usize,
) -> usize {
    match buf.prev_newline_emacs_byte(EmacsBytePos::new(byte_pos), EmacsBytePos::new(begv)) {
        Some(nl) => nl.get() + 1,
        None => begv,
    }
}

/// Find the end of the line containing `byte_pos`, but not past `zv`.
fn line_end_byte_narrowed(buf: &crate::buffer::Buffer, byte_pos: usize, zv: usize) -> usize {
    buf.next_newline_emacs_byte(EmacsBytePos::new(byte_pos), EmacsBytePos::new(zv))
        .map(EmacsBytePos::get)
        .unwrap_or(zv)
}

// ===========================================================================
// Point motion hooks and intangible support
// ===========================================================================

/// Fast check shared by `goto-char`, `forward-line`, `beginning-of-line`,
/// `end-of-line`, and `forward-char`: returns `true` when neither `intangible`
/// adjustment nor `point-left`/`point-entered` hooks can run.
#[inline]
pub(crate) fn point_motion_hooks_skipped<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buf: &crate::buffer::Buffer,
) -> bool {
    buffer_point_motion_hooks_skipped(vars, buf)
}

pub(crate) fn check_point_motion_hooks<H: EditHost>(
    host: &mut H,
    old_byte: EmacsBytePos,
    new_byte: EmacsBytePos,
) -> Result<(), Flow> {
    if old_byte == new_byte {
        return Ok(());
    }
    // GNU `src/intervals.c:1879-1883`: skip hook dispatch when neither
    // motion properties nor uninhibited motion hooks can fire in `buf`.
    {
        let (edit, vars) = host.edit_and_vars();
        let Some(buf) = edit.buffers.current_buffer() else {
            return Ok(());
        };
        if point_motion_hooks_skipped(vars, buf) {
            return Ok(());
        }
    }
    let syms = point_motion_property_symbols();
    let (old_lisp, new_lisp, leave_before, leave_after, enter_before, enter_after) = {
        let (edit, vars) = host.edit_and_vars();
        let current_id = match edit.buffers.current_buffer_id() {
            Some(id) => id,
            None => return Ok(()),
        };
        let buf = match edit.buffers.get(current_id) {
            Some(b) => b,
            None => return Ok(()),
        };
        let ol = byte_to_char_pos(buf, old_byte);
        let nl = byte_to_char_pos(buf, new_byte);
        let leave_before =
            point_motion_property(vars, &edit.buffers, buf, old_byte, false, syms.point_left());
        let leave_after =
            point_motion_property(vars, &edit.buffers, buf, old_byte, true, syms.point_left());
        let enter_before = point_motion_property(
            vars,
            &edit.buffers,
            buf,
            new_byte,
            false,
            syms.point_entered(),
        );
        let enter_after = point_motion_property(
            vars,
            &edit.buffers,
            buf,
            new_byte,
            true,
            syms.point_entered(),
        );
        (ol, nl, leave_before, leave_after, enter_before, enter_after)
    };

    if leave_before != enter_before && leave_before.is_truthy() {
        host.apply(
            leave_before,
            &[Value::fixnum(old_lisp), Value::fixnum(new_lisp)],
        )?;
    }
    if leave_after != enter_after && leave_after.is_truthy() {
        host.apply(
            leave_after,
            &[Value::fixnum(old_lisp), Value::fixnum(new_lisp)],
        )?;
    }
    if enter_before != leave_before && enter_before.is_truthy() {
        host.apply(
            enter_before,
            &[Value::fixnum(old_lisp), Value::fixnum(new_lisp)],
        )?;
    }
    if enter_after != leave_after && enter_after.is_truthy() {
        host.apply(
            enter_after,
            &[Value::fixnum(old_lisp), Value::fixnum(new_lisp)],
        )?;
    }
    Ok(())
}

fn point_motion_property<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::Buffer,
    point_byte: EmacsBytePos,
    after_point: bool,
    property: Value,
) -> Value {
    let accessible = buf.accessible_emacs_byte_region();
    if after_point {
        if point_byte >= accessible.end() {
            return Value::NIL;
        }
        lookup_buffer_text_property(vars, buffers, buf, point_byte.get(), property)
    } else {
        if point_byte <= accessible.start() {
            return Value::NIL;
        }
        lookup_buffer_text_property(
            vars,
            buffers,
            buf,
            point_byte.saturating_sub_len(EmacsByteLen::new(1)).get(),
            property,
        )
    }
}

fn lookup_buffer_char_property<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::Buffer,
    byte_pos: usize,
    prop: Value,
) -> Value {
    if byte_pos >= buf.total_emacs_byte_len().get() {
        return Value::NIL;
    }
    if let Some((value, _overlay)) =
        buffer_overlay_property_at_byte_pos(vars, buffers, buf, byte_pos, prop, None)
    {
        return value;
    }
    lookup_buffer_text_property(vars, buffers, buf, byte_pos, prop)
}

fn next_char_property_change(
    buf: &crate::buffer::Buffer,
    byte_pos: EmacsBytePos,
) -> Option<EmacsBytePos> {
    let accessible = buf.accessible_emacs_byte_region();
    let text_next = buf
        .text_props_next_change_after_emacs_byte_pos(byte_pos)
        .filter(|next| *next <= accessible.end());
    let overlay_next = buf
        .overlays
        .next_boundary_after_until_emacs_byte_pos(byte_pos, accessible.end());
    match (text_next, overlay_next) {
        (Some(text), Some(overlay)) => Some(text.min(overlay)),
        (Some(text), None) => Some(text),
        (None, Some(overlay)) => Some(overlay),
        (None, None) => None,
    }
}

fn previous_char_property_change(
    buf: &crate::buffer::Buffer,
    byte_pos: EmacsBytePos,
) -> Option<EmacsBytePos> {
    let accessible = buf.accessible_emacs_byte_region();
    let text_prev = buf
        .text_props_previous_change_before_emacs_byte_pos(byte_pos)
        .filter(|prev| *prev >= accessible.start());
    let overlay_prev = buf
        .overlays
        .previous_boundary_before_since_emacs_byte_pos(byte_pos, accessible.start());
    match (text_prev, overlay_prev) {
        (Some(text), Some(overlay)) => Some(text.max(overlay)),
        (Some(text), None) => Some(text),
        (None, Some(overlay)) => Some(overlay),
        (None, None) => None,
    }
}

pub(crate) fn adjust_for_intangible<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    pos: EmacsBytePos,
    direction: i32,
) -> EmacsBytePos {
    let Some(buf) = buffers.current_buffer() else {
        return pos;
    };
    if point_motion_hooks_skipped(vars, buf) {
        return pos;
    }
    let intangible_sym = point_motion_property_symbols().intangible();
    let accessible = buf.accessible_emacs_byte_region();
    let intangible = lookup_buffer_char_property(vars, buffers, buf, pos.get(), intangible_sym);
    if !intangible.is_truthy() {
        return pos;
    }
    let mut cursor = pos;
    if direction >= 0 {
        loop {
            match next_char_property_change(buf, cursor) {
                Some(next) => {
                    let prop =
                        lookup_buffer_char_property(vars, buffers, buf, next.get(), intangible_sym);
                    cursor = next;
                    if prop != intangible {
                        break;
                    }
                }
                None => {
                    cursor = accessible.end();
                    break;
                }
            }
        }
    } else {
        loop {
            match previous_char_property_change(buf, cursor) {
                Some(prev) => {
                    let check = prev.saturating_sub_len(EmacsByteLen::new(1));
                    let prop = lookup_buffer_char_property(
                        vars,
                        buffers,
                        buf,
                        check.get(),
                        intangible_sym,
                    );
                    cursor = prev;
                    if prop != intangible {
                        break;
                    }
                }
                None => {
                    cursor = accessible.start();
                    break;
                }
            }
        }
    }
    cursor
}

// ===========================================================================
// Position predicates
// ===========================================================================

/// (bobp) -- at beginning of buffer?
///
/// `bobp` as registered: fixed arity 0, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a0` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_bobp_0(buffers: &BufferManager) -> EvalResult {
    let args: [Value; 0] = [];
    expect_args("bobp", &args, 0)?;
    let buf = current_buffer_in_manager(buffers)?;
    Ok(Value::bool_val(
        buf.point_emacs_byte_pos() == buf.accessible_emacs_byte_region().start(),
    ))
}

/// (eobp) -- at end of buffer?
///
/// `eobp` as registered: fixed arity 0, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a0` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_eobp_0(buffers: &BufferManager) -> EvalResult {
    let args: [Value; 0] = [];
    expect_args("eobp", &args, 0)?;
    let buf = current_buffer_in_manager(buffers)?;
    Ok(Value::bool_val(
        buf.point_emacs_byte_pos() == buf.accessible_emacs_byte_region().end(),
    ))
}

/// (bolp) -- at beginning of line?
///
/// `bolp` as registered: fixed arity 0, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a0` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_bolp_0(buffers: &BufferManager) -> EvalResult {
    let args: [Value; 0] = [];
    expect_args("bolp", &args, 0)?;
    let buf = current_buffer_in_manager(buffers)?;
    let point = buf.point_emacs_byte_pos();
    if point == buf.accessible_emacs_byte_region().start() {
        return Ok(Value::T);
    }
    Ok(Value::bool_val(
        point == EmacsBytePos::ZERO
            || buf.char_code_before_emacs_byte_pos(point) == Some('\n' as u32),
    ))
}

/// (eolp) -- at end of line?
///
/// `eolp` as registered: fixed arity 0, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a0` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_eolp_0(buffers: &BufferManager) -> EvalResult {
    let args: [Value; 0] = [];
    expect_args("eolp", &args, 0)?;
    let buf = current_buffer_in_manager(buffers)?;
    let point = buf.point_emacs_byte_pos();
    if point == buf.accessible_emacs_byte_region().end() {
        return Ok(Value::T);
    }
    match buf.char_code_after_emacs_byte_pos(point) {
        Some(code) if code == '\n' as u32 => Ok(Value::T),
        _ => Ok(Value::NIL),
    }
}

// ===========================================================================
// Line operations
// ===========================================================================

/// (line-beginning-position &optional N)
/// Compute the unconstrained beginning-of-line position for the current
/// buffer's point after moving `n - 1` lines. Returns `(bol_charpos,
/// orig_charpos, lines_moved)` mirroring GNU's static `bol` helper
/// (editfns.c) plus the original PT used as anchor for field constraint.
#[doc(hidden)]
pub fn pos_bol_compute(
    buffers: &BufferManager,
    scan_count: i64,
) -> Result<(BufferLispPos, BufferLispPos, i64), Flow> {
    let buf = current_buffer_in_manager(buffers)?;
    let accessible = buf.accessible_emacs_byte_region();
    let begv = accessible.start().get();
    let zv = accessible.end().get();
    let point = buf.point_emacs_byte_pos();
    let mut pos = point.get();
    let mut moved: i64 = 0;
    if scan_count != 0 {
        let (new_pos, actual_moved) = move_by_lines_narrowed(buf, pos, scan_count, begv, zv);
        pos = new_pos;
        moved = actual_moved;
    }
    // GNU `bol` (editfns.c) asks `scan_newline_from_point` for N - 1 lines.
    // If a forward scan reaches ZV before finding enough newlines, the
    // returned position is ZV itself, not the beginning of the final
    // unterminated line containing ZV.  `delete-line` relies on this via
    // `(pos-bol 2)` to delete the last line of a buffer.
    let bol = if scan_count > 0 && moved != scan_count && pos == zv {
        zv
    } else {
        line_beginning_byte_narrowed(buf, pos, begv)
    };
    Ok((
        buf.emacs_byte_pos_to_position(EmacsBytePos::new(bol)),
        buf.emacs_byte_pos_to_position(point),
        moved,
    ))
}

/// Compute the unconstrained end-of-line position for the current buffer's
/// point after moving `n - 1` lines. Returns `(eol_charpos, orig_charpos)`,
/// mirroring GNU's static `eol` helper (editfns.c).
#[doc(hidden)]
pub fn pos_eol_compute(
    buffers: &BufferManager,
    scan_count: i64,
) -> Result<(BufferLispPos, BufferLispPos), Flow> {
    let buf = current_buffer_in_manager(buffers)?;
    let accessible = buf.accessible_emacs_byte_region();
    let begv = accessible.start().get();
    let zv = accessible.end().get();
    let point = buf.point_emacs_byte_pos();
    let mut pos = point.get();
    let mut moved = 0;
    let delta = scan_count.saturating_sub(1);
    if delta != 0 {
        let (new_pos, actual_moved) = move_by_lines_narrowed(buf, pos, delta, begv, zv);
        pos = new_pos;
        moved = actual_moved;
    }
    let eol = if delta != 0 && moved != delta && pos == begv {
        begv
    } else {
        line_end_byte_narrowed(buf, pos, zv)
    };
    Ok((
        buf.emacs_byte_pos_to_position(EmacsBytePos::new(eol)),
        buf.emacs_byte_pos_to_position(point),
    ))
}

/// `line-beginning-position` as registered: fixed arity 1, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a1` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_line_beginning_position_1<H: EditHost>(host: &mut H, n: Value) -> EvalResult {
    let args: [Value; 1] = [n];
    expect_max_args("line-beginning-position", &args, 1)?;
    let scan_count = line_beginning_scan_count_arg(&args)?;
    let (bol_charpos, orig_charpos, count) = {
        let (edit, _vars) = host.edit_and_vars();
        pos_bol_compute(&edit.buffers, scan_count)?
    };
    // GNU `Fline_beginning_position` (editfns.c:700) constrains the result to
    // the current input field. ESCAPE-FROM-EDGE is t when any lines were
    // scanned (count != 0), nil otherwise; ONLY-IN-LINE is always t.
    super::buffer::builtin_constrain_to_field_5(
        host,
        &[
            Value::from_fixnum(bol_charpos.into()),
            Value::from_fixnum(orig_charpos.into()),
            if count != 0 { Value::T } else { Value::NIL },
            Value::T,
            Value::NIL,
        ],
    )
}

/// (line-end-position &optional N)
///
/// `line-end-position` as registered: fixed arity 1, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a1` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_line_end_position_1<H: EditHost>(host: &mut H, n: Value) -> EvalResult {
    let args: [Value; 1] = [n];
    expect_max_args("line-end-position", &args, 1)?;
    let scan_count = line_end_scan_count_arg(&args)?;
    let (eol_charpos, orig_charpos) = {
        let (edit, _vars) = host.edit_and_vars();
        pos_eol_compute(&edit.buffers, scan_count)?
    };
    // GNU `Fline_end_position` (editfns.c:755): constrain to current input
    // field with ESCAPE-FROM-EDGE = nil and ONLY-IN-LINE = t.
    super::buffer::builtin_constrain_to_field_5(
        host,
        &[
            Value::from_fixnum(eol_charpos.into()),
            Value::from_fixnum(orig_charpos.into()),
            Value::NIL,
            Value::T,
            Value::NIL,
        ],
    )
}

/// The narrowing policy for `line-number-at-pos` newline counting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LineNumberScope {
    Accessible(AccessibleEmacsByteRange),
    Absolute,
}

impl LineNumberScope {
    /// Return the only byte range that may be counted for this scope.
    ///
    /// GNU `Fline_number_at_pos` clips non-absolute positions to `[BEGV, ZV]`
    /// after resolving markers and numeric positions.  Coupling the origin and
    /// endpoint policy prevents a caller from counting from `BEGV` to an
    /// unclipped marker beyond `ZV`.
    fn counting_range(self, position: EmacsBytePos) -> EmacsByteRange {
        match self {
            Self::Accessible(bounds) => EmacsByteRange::new(bounds.start(), bounds.clamp(position)),
            Self::Absolute => EmacsByteRange::new(EmacsBytePos::ZERO, position),
        }
    }
}

/// (line-number-at-pos &optional POS ABSOLUTE)
#[doc(hidden)]
pub fn builtin_line_number_at_pos(
    buffers: &BufferManager,
    pos_arg: Value,
    absolute: Value,
) -> EvalResult {
    let buf = buffers.current_buffer().ok_or_else(no_buffer)?;
    let current_buffer_id = buf.id;
    let byte_pos = if pos_arg.is_nil() {
        buf.point_emacs_byte_pos()
    } else {
        match pos_arg.kind() {
            ValueKind::Veclike(VecLikeType::Marker) => {
                let marker = pos_arg.as_marker_data().unwrap();
                if marker.buffer_id() == Some(current_buffer_id) && marker.chained() {
                    marker.bytepos
                } else {
                    char_pos_to_byte(buf, marker.charpos.to_lisp())
                }
            }
            ValueKind::Fixnum(pos) => {
                let beg = LispCharPos1::ONE.as_i64();
                let z = buf.z_lisp_char_pos().as_i64();
                if pos < beg || pos > z {
                    return Err(signal(
                        LispCondition::ArgsOutOfRange,
                        vec![pos_arg, Value::fixnum(beg), Value::fixnum(z)],
                    ));
                }
                char_pos_to_byte(buf, LispCharPos1::new(pos))
            }
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("fixnump"), pos_arg],
                ));
            }
        }
    };
    let scope = if absolute.is_truthy() {
        LineNumberScope::Absolute
    } else {
        LineNumberScope::Accessible(buf.accessible_emacs_byte_region())
    };
    let range = scope.counting_range(byte_pos);
    // GNU `count_lines` -> `display_count_lines`, which honors
    // `selective-display` t by ending lines at `\r` too.
    let line_num = buf.count_line_ends_emacs_byte(
        range.start(),
        range.end().max(range.start()),
        buf.line_end_for_counting(),
    ) + 1;
    Ok(Value::fixnum(line_num as i64))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// (count-lines BEG END)
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_count_lines(buffers: &BufferManager, args: &[Value]) -> EvalResult {
    expect_min_args("count-lines", &args, 2)?;
    expect_max_args("count-lines", &args, 3)?;
    let current_id = buffers.current_buffer_id().ok_or_else(no_buffer)?;
    let beg = crate::emacs_core::position::fix_position_with_buffers(buffers, &args[0])?;
    let end = crate::emacs_core::position::fix_position_with_buffers(buffers, &args[1])?;
    let range = super::buffer::normalize_narrow_region_in_buffers(
        buffers,
        current_id,
        LispCharPos1::new(beg),
        LispCharPos1::new(end),
        args[0],
        args[1],
    )?;
    let buf = buffers.current_buffer().ok_or_else(no_buffer)?;
    let s = range.start();
    let e = range.end();
    let mut n = count_newlines(buf, s, e);
    // GNU Emacs: "can be one more if START is not equal to END and the
    // greater of them is not at the start of a line."
    // i.e., if the region is non-empty and the char before `e` is not '\n'.
    if s != e && e.get() > 0 && buf.char_code_before_emacs_byte_pos(e) != Some('\n' as u32) {
        n += 1;
    }
    Ok(Value::fixnum(n as i64))
}

/// (forward-line &optional N) -> integer
///
/// `forward-line` as registered: fixed arity 1, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a1` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_forward_line_1<H: EditHost>(host: &mut H, n: Value) -> EvalResult {
    let args: [Value; 1] = [n];
    let line_arg = optional_line_count_arg(&args, 1)?;
    let n = line_arg.count;
    let (current_id, accessible, pt, new_pos, moved) = {
        let (edit, _vars) = host.edit_and_vars();
        let current_id = edit.buffers.current_buffer_id().ok_or_else(no_buffer)?;
        let buf = edit.buffers.get(current_id).ok_or_else(no_buffer)?;
        let accessible = buf.accessible_emacs_byte_region();
        let pt = buf.point_emacs_byte_pos();
        let (new_pos, moved) = move_by_lines_narrowed(
            buf,
            pt.get(),
            n,
            accessible.start().get(),
            accessible.end().get(),
        );
        (current_id, accessible, pt, new_pos, moved)
    };
    let old_byte = pt;
    let new_pos = EmacsBytePos::new(new_pos);
    let direction = if n >= 0 { 1 } else { -1 };
    let (adjusted, skip_motion_hooks) = {
        let (edit, vars) = host.edit_and_vars();
        let skip = edit
            .buffers
            .get(current_id)
            .is_some_and(|buf| point_motion_hooks_skipped(vars, buf));
        let adjusted = if skip {
            new_pos
        } else {
            adjust_for_intangible(vars, &edit.buffers, new_pos, direction)
        };
        (adjusted, skip)
    };
    {
        let (edit, _vars) = host.edit_and_vars();
        let _ = edit
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, adjusted);
    }

    let mut shortage = n - moved;
    if shortage != 0
        && n > 0
        && accessible.start() < accessible.end()
        && new_pos != pt
        && new_pos.get() > 0
    {
        let at_line_start = {
            let (edit, _vars) = host.edit_and_vars();
            edit.buffers.get(current_id).is_some_and(|buf| {
                buf.char_code_before_emacs_byte_pos(new_pos) == Some('\n' as u32)
            })
        };
        if !at_line_start {
            shortage -= 1;
        }
    }
    if !skip_motion_hooks {
        check_point_motion_hooks(host, old_byte, adjusted)?;
    }
    Ok(line_count_result(line_arg, shortage))
}

/// (beginning-of-line &optional N)
///
/// `beginning-of-line` as registered: fixed arity 1, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a1` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_beginning_of_line_1<H: EditHost>(host: &mut H, n: Value) -> EvalResult {
    let args: [Value; 1] = [n];
    let n = if args.is_empty() || args[0].is_nil() {
        1
    } else {
        expect_fixnum(&args[0])?
    };
    // GNU `Fbeginning_of_line` (cmds.c:148) is literally
    // `SET_PT (XFIXNUM (Fline_beginning_position (n)))`. Delegate to our
    // line-beginning-position builtin so field constraints
    // (`Fconstrain_to_field`) apply uniformly.
    let constrained = builtin_line_beginning_position_1(host, Value::fixnum(n))?;
    let target_char = match constrained.kind() {
        ValueKind::Fixnum(v) => v,
        _ => return Ok(Value::NIL),
    };
    let (current_id, target_byte, old_byte, skip_motion_hooks) = {
        let (edit, vars) = host.edit_and_vars();
        let current_id = edit.buffers.current_buffer_id().ok_or_else(no_buffer)?;
        let buf = edit.buffers.get(current_id).ok_or_else(no_buffer)?;
        let target_byte =
            buf.char_pos_to_emacs_byte_pos_clamped(LispCharPos1::new(target_char).to_char_pos());
        let old_byte = buf.point_emacs_byte_pos();
        let skip = point_motion_hooks_skipped(vars, buf);
        (current_id, target_byte, old_byte, skip)
    };
    let adjusted = if skip_motion_hooks {
        target_byte
    } else {
        let (edit, vars) = host.edit_and_vars();
        adjust_for_intangible(vars, &edit.buffers, target_byte, -1)
    };
    {
        let (edit, _vars) = host.edit_and_vars();
        let _ = edit
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, adjusted);
    }
    if !skip_motion_hooks {
        check_point_motion_hooks(host, old_byte, adjusted)?;
    }
    Ok(Value::NIL)
}

/// (end-of-line &optional N)
///
/// `end-of-line` as registered: fixed arity 1, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a1` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_end_of_line_1<H: EditHost>(host: &mut H, n: Value) -> EvalResult {
    let args: [Value; 1] = [n];
    let n = if args.is_empty() || args[0].is_nil() {
        1
    } else {
        expect_fixnum(&args[0])?
    };
    // GNU `Fend_of_line` (cmds.c:172) calls `Fline_end_position` (which
    // applies field constraints) then SET_PTs to that, looping over
    // intangible-then-newline corner cases. Mirror that pattern.
    let (current_id, old_byte) = {
        let (edit, _vars) = host.edit_and_vars();
        let current_id = edit.buffers.current_buffer_id().ok_or_else(no_buffer)?;
        let old_byte = {
            let buf = edit.buffers.get(current_id).ok_or_else(no_buffer)?;
            buf.point_emacs_byte_pos()
        };
        (current_id, old_byte)
    };
    let constrained = builtin_line_end_position_1(host, Value::fixnum(n))?;
    let target_char = match constrained.kind() {
        ValueKind::Fixnum(v) => v,
        _ => return Ok(Value::NIL),
    };
    let (target_byte, skip_motion_hooks) = {
        let (edit, vars) = host.edit_and_vars();
        let buf = edit.buffers.get(current_id).ok_or_else(no_buffer)?;
        let target_byte =
            buf.char_pos_to_emacs_byte_pos_clamped(LispCharPos1::new(target_char).to_char_pos());
        let skip = point_motion_hooks_skipped(vars, buf);
        (target_byte, skip)
    };
    let adjusted = if skip_motion_hooks {
        target_byte
    } else {
        let (edit, vars) = host.edit_and_vars();
        adjust_for_intangible(vars, &edit.buffers, target_byte, 1)
    };
    {
        let (edit, _vars) = host.edit_and_vars();
        let _ = edit
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, adjusted);
    }
    if !skip_motion_hooks {
        check_point_motion_hooks(host, old_byte, adjusted)?;
    }
    Ok(Value::NIL)
}

// ===========================================================================
// Character movement
// ===========================================================================

/// (forward-char &optional N)
///
/// Mirrors GNU `Fforward_char` (`src/cmds.c:69`) and `move_point` at
/// `src/cmds.c:36`. The accessible portion of the buffer is bounded by
/// `BEGV` / `ZV` (the narrowing region), not the absolute buffer
/// extents — `forward-char` must clamp to and signal against those
/// fields, otherwise narrowing is silently ignored (audit §7.1).
///
/// Registered with fixed arity 1, called straight off the bytecode stack like
/// GNU `funcall_subr`'s `a1` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_forward_char_1<H: EditHost>(host: &mut H, n: Value) -> EvalResult {
    move_characters(host, n, CharacterMotion::Forward)
}

/// Direction of a character-count request. Counts remain integers through
/// movement: negating the most-negative Lisp fixnum never re-tags it.
/// This scalar request has no mutable state or mutator affinity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharacterMotion {
    Forward,
    Backward,
}

static_assertions::assert_impl_all!(CharacterMotion: Send, Sync);

fn move_characters<H: EditHost>(host: &mut H, count: Value, motion: CharacterMotion) -> EvalResult {
    let count = neovm_value::tagged::value::Fixnum::try_from(if count.is_nil() {
        1
    } else {
        expect_fixnum(&count)?
    })
    .map_err(|error| match error {
        neovm_value::tagged::value::FixnumRangeError::OutOfRange(_) => {
            signal(LispCondition::OverflowError, vec![])
        }
    })?;
    let displacement = match motion {
        CharacterMotion::Forward => i64::from(count),
        CharacterMotion::Backward => -i64::from(count),
    };
    {
        let (edit, vars) = host.edit_and_vars();
        let buf = edit.buffers.current_buffer_mut().ok_or_else(no_buffer)?;
        if buf.step_point_by_chars_fast(displacement) == crate::buffer::FastPointMoveResult::Moved {
            return Ok(Value::NIL);
        }
        if point_motion_hooks_skipped(vars, buf)
            && buf.step_point_by_chars_without_motion_hooks(displacement)
                == crate::buffer::FastPointMoveResult::Moved
        {
            return Ok(Value::NIL);
        }
    }
    let (current_id, old_byte, cur_char, begv_char, zv_char, new_byte, skip_motion_hooks) = {
        let (edit, vars) = host.edit_and_vars();
        let current_id = edit.buffers.current_buffer_id().ok_or_else(no_buffer)?;
        let buf = edit.buffers.get(current_id).ok_or_else(no_buffer)?;
        let old_byte = buf.point_emacs_byte_pos();
        let cur_char = buf.point_char_pos().get();
        let begv_char = buf.point_min_char_pos().get();
        let zv_char = buf.point_max_char_pos().get();
        let desired = cur_char as i64 + displacement;
        let clamped_char = desired.clamp(begv_char as i64, zv_char as i64) as usize;
        let skip = point_motion_hooks_skipped(vars, buf);
        (
            current_id,
            old_byte,
            cur_char,
            begv_char,
            zv_char,
            buf.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(clamped_char)),
            skip,
        )
    };
    let adjusted = if skip_motion_hooks {
        new_byte
    } else {
        let direction = if displacement >= 0 { 1 } else { -1 };
        let (edit, vars) = host.edit_and_vars();
        adjust_for_intangible(vars, &edit.buffers, new_byte, direction)
    };
    {
        let (edit, _vars) = host.edit_and_vars();
        let _ = edit
            .buffers
            .goto_buffer_emacs_byte_pos(current_id, adjusted);
    }
    // GNU `move_point`: signal beginning-of-buffer / end-of-buffer when
    // the requested position falls outside the accessible portion.
    let desired = cur_char as i64 + displacement;
    if desired < begv_char as i64 {
        return Err(signal(LispCondition::BeginningOfBuffer, vec![]));
    }
    if desired > zv_char as i64 {
        return Err(signal(LispCondition::EndOfBuffer, vec![]));
    }
    if !skip_motion_hooks {
        check_point_motion_hooks(host, old_byte, adjusted)?;
    }
    Ok(Value::NIL)
}

/// (backward-char &optional N)
#[doc(hidden)]
#[inline]
pub fn builtin_backward_char<H: EditHost>(host: &mut H, n: Value) -> EvalResult {
    move_characters(host, n, CharacterMotion::Backward)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumString, IntoPrimitive, TryFromPrimitive)]
#[repr(u8)]
#[strum(serialize_all = "lowercase")]
enum SkipCharClass {
    Alnum = 1,
    Alpha = 2,
    Word = 3,
    Graph = 4,
    Print = 5,
    Lower = 6,
    Upper = 7,
    Punct = 8,
    Cntrl = 9,
    Digit = 10,
    Xdigit = 11,
    Blank = 12,
    Space = 13,
    Multibyte = 14,
    Nonascii = 15,
    Ascii = 16,
    Unibyte = 17,
}

#[derive(Clone, Debug)]
struct SkipCharsSet {
    negate: bool,
    ranges: Vec<(u32, u32)>,
    classes: Vec<SkipCharClass>,
}

/// Parse GNU ISO C character class syntax used by `skip_chars`.
///
/// Mirrors GNU `re_wctype_parse`: only a leading `[:name:]` token is a class;
/// if the token is closed but the class name is invalid, `skip_chars` signals
/// `Invalid ISO C character class`.  If there is no closing `:]`, the leading
/// `[` is treated as an ordinary character by the caller.
fn parse_skip_char_class(codes: &[u32], i: usize) -> Result<Option<(SkipCharClass, usize)>, Flow> {
    if codes.get(i) != Some(&('[' as u32)) || codes.get(i + 1) != Some(&(':' as u32)) {
        return Ok(None);
    }

    let mut end = i + 2;
    while end + 1 < codes.len() {
        if codes[end] == ':' as u32 && codes[end + 1] == ']' as u32 {
            let name: String = codes[i + 2..end]
                .iter()
                .filter_map(|code| char::from_u32(*code))
                .collect();
            let Ok(class) = name.parse::<SkipCharClass>() else {
                return Err(signal(
                    "error",
                    vec![Value::string("Invalid ISO C character class")],
                ));
            };
            return Ok(Some((class, end + 2)));
        }
        end += 1;
    }

    Ok(None)
}

/// Parse a skip-chars set matching GNU `syntax.c:skip_chars` behavior.
/// Handles `\` as escape character, `-` as range operator, and ISO C
/// character classes such as `[:alpha:]`.
fn parse_skip_chars_set(codes: &[u32]) -> Result<SkipCharsSet, Flow> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut classes: Vec<SkipCharClass> = Vec::new();
    let mut negate = false;
    let mut i = 0;

    if i < codes.len() && codes[i] == '^' as u32 {
        negate = true;
        i += 1;
    }

    while i < codes.len() {
        if let Some((class, next_i)) = parse_skip_char_class(codes, i)? {
            if !classes.contains(&class) {
                classes.push(class);
            }
            i = next_i;
            continue;
        }

        // Handle backslash escape (GNU syntax.c: `\-` = literal `-`)
        let c = if codes[i] == '\\' as u32 && i + 1 < codes.len() {
            i += 1;
            codes[i]
        } else {
            codes[i]
        };
        i += 1;

        // Check for range: c followed by `-` and another char
        if i + 1 < codes.len() && codes[i] == '-' as u32 {
            i += 1; // skip '-'
            let end_c = if codes[i] == '\\' as u32 && i + 1 < codes.len() {
                i += 1;
                codes[i]
            } else {
                codes[i]
            };
            i += 1;
            if c <= end_c {
                ranges.push((c, end_c));
            }
        } else {
            ranges.push((c, c));
        }
    }

    Ok(SkipCharsSet {
        negate,
        ranges,
        classes,
    })
}

fn skip_char_in_explicit_ranges(set: &SkipCharsSet, code: u32) -> bool {
    set.ranges
        .iter()
        .any(|(start, end)| code >= *start && code <= *end)
}

fn skip_char_class_matches(class: SkipCharClass, code: u32, syntax_table: SyntaxTableView) -> bool {
    match class {
        SkipCharClass::Alnum => {
            is_ascii_alpha_code(code) || is_ascii_digit_code(code) || non_ascii_alnum(code)
        }
        SkipCharClass::Alpha => is_ascii_alpha_code(code) || non_ascii_alpha(code),
        SkipCharClass::Blank => {
            code == b' ' as u32 || code == b'\t' as u32 || non_ascii_blank(code)
        }
        SkipCharClass::Cntrl => code < 0x20 || code == 0x7f,
        SkipCharClass::Digit => is_ascii_digit_code(code),
        SkipCharClass::Graph => {
            if code <= 0xff {
                code > b' ' as u32 && !(0x7f..=0xa0).contains(&code)
            } else {
                char::from_u32(code).is_some_and(|ch| !ch.is_control() && !ch.is_whitespace())
            }
        }
        SkipCharClass::Lower => char::from_u32(code).is_some_and(char::is_lowercase),
        SkipCharClass::Print => {
            if code <= 0xff {
                code >= b' ' as u32 && !(0x7f..=0x9f).contains(&code)
            } else {
                char::from_u32(code).is_some_and(|ch| !ch.is_control())
            }
        }
        SkipCharClass::Punct => {
            if code < 0x80 {
                code > b' ' as u32
                    && code < 0x7f
                    && !is_ascii_alpha_code(code)
                    && !is_ascii_digit_code(code)
            } else {
                syntax_table.char_syntax_code(code) != SyntaxClass::Word
            }
        }
        SkipCharClass::Space => syntax_table.char_syntax_code(code) == SyntaxClass::Whitespace,
        SkipCharClass::Upper => char::from_u32(code).is_some_and(char::is_uppercase),
        SkipCharClass::Xdigit => (code as u8).is_ascii_hexdigit() && code <= 0x7f,
        SkipCharClass::Ascii => code < 0x80,
        SkipCharClass::Word => syntax_table.char_syntax_code(code) == SyntaxClass::Word,
        SkipCharClass::Nonascii => code >= 0x80,
        // Neomacs stores raw byte characters as Emacs character codes in the
        // 0x3FFF80..0x3FFFFF range, matching GNU's BYTE8_TO_CHAR space.
        SkipCharClass::Unibyte => code <= 0xff || (0x3f_ff80..=0x3f_ffff).contains(&code),
        SkipCharClass::Multibyte => {
            !skip_char_class_matches(SkipCharClass::Unibyte, code, syntax_table)
        }
    }
}

fn skip_char_matches(set: &SkipCharsSet, code: u32, syntax_table: SyntaxTableView) -> bool {
    let in_set = set
        .classes
        .iter()
        .any(|class| skip_char_class_matches(*class, code, syntax_table))
        || skip_char_in_explicit_ranges(set, code);
    if set.negate { !in_set } else { in_set }
}

fn non_ascii_alpha(code: u32) -> bool {
    code >= 0x80 && char::from_u32(code).is_some_and(char::is_alphabetic)
}

fn is_ascii_alpha_code(code: u32) -> bool {
    code <= 0x7f && (code as u8).is_ascii_alphabetic()
}

fn is_ascii_digit_code(code: u32) -> bool {
    code <= 0x7f && (code as u8).is_ascii_digit()
}

fn non_ascii_alnum(code: u32) -> bool {
    code >= 0x80 && char::from_u32(code).is_some_and(char::is_alphanumeric)
}

fn non_ascii_blank(code: u32) -> bool {
    code >= 0x80
        && char::from_u32(code).is_some_and(|ch| ch.is_whitespace() && ch != '\n' && ch != '\r')
}

/// Relationship between a `skip-chars-*` pattern string's multibyteness and
/// the current buffer's multibyteness, mirroring GNU `skip_chars`
/// (`src/syntax.c:1897-1916`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkipCharsRepresentation {
    Same,
    UnibytePatternInMultibyteBuffer,
    MultibytePatternInUnibyteBuffer,
}

impl SkipCharsRepresentation {
    fn from_flags(pattern_multibyte: bool, buffer_multibyte: bool) -> Self {
        match (pattern_multibyte, buffer_multibyte) {
            (true, true) | (false, false) => Self::Same,
            (false, true) => Self::UnibytePatternInMultibyteBuffer,
            (true, false) => Self::MultibytePatternInUnibyteBuffer,
        }
    }
}

/// Parse a `skip-chars-*` STRING into its character set. GNU `skip_chars`:
/// a unibyte STRING's bytes `0x80..=0xFF` mean eight-bit characters when the
/// buffer is multibyte, and a multibyte STRING's eight-bit characters map back
/// to unibyte bytes when the buffer is unibyte (`CHAR_TO_BYTE_SAFE`).
fn skip_chars_set(buffers: &BufferManager, string: Value) -> Result<SkipCharsSet, Flow> {
    let Some(lisp_string) = string.as_lisp_string() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), string],
        ));
    };
    let codes = neovm_value::strings_core::lisp_string_char_codes(lisp_string);
    let mut set = parse_skip_chars_set(&codes)?;
    let buffer_multibyte = buffers
        .current_buffer()
        .is_some_and(|buf| buf.get_multibyte());
    match SkipCharsRepresentation::from_flags(lisp_string.is_multibyte(), buffer_multibyte) {
        SkipCharsRepresentation::Same => {}
        SkipCharsRepresentation::UnibytePatternInMultibyteBuffer => {
            let byte8 = |code: u32| neovm_value::emacs_char::byte8_to_char(code.min(0xFF) as u8);
            let mut ranges = Vec::with_capacity(set.ranges.len());
            for &(lo, hi) in &set.ranges {
                if hi < 0x80 {
                    ranges.push((lo, hi));
                    continue;
                }
                if lo < 0x80 {
                    ranges.push((lo, 0x7F));
                }
                ranges.push((byte8(lo.max(0x80)), byte8(hi)));
            }
            set.ranges = ranges;
        }
        SkipCharsRepresentation::MultibytePatternInUnibyteBuffer => {
            // GNU `skip_chars` (`src/syntax.c:1897-1916`, `CHAR_TO_BYTE_SAFE`):
            // ASCII stays as-is, eight-bit characters (`0x3FFF80..=0x3FFFFF`)
            // map to their unibyte bytes (`0x80..=0xFF`), and non-ASCII
            // Unicode characters (`0x80..=0x3FFF7F`) cannot match any byte in
            // a unibyte buffer.
            const BYTE8_MIN: u32 = neovm_value::emacs_char::MAX_5_BYTE_CHAR + 1;
            const BYTE8_MAX: u32 = neovm_value::emacs_char::MAX_CHAR;
            let mut ranges = Vec::with_capacity(set.ranges.len());
            for &(lo, hi) in &set.ranges {
                if lo <= 0x7F {
                    ranges.push((lo, hi.min(0x7F)));
                }
                let b8_lo = lo.max(BYTE8_MIN);
                let b8_hi = hi.min(BYTE8_MAX);
                if b8_lo <= b8_hi {
                    ranges.push((
                        neovm_value::emacs_char::char_to_byte8(b8_lo) as u32,
                        neovm_value::emacs_char::char_to_byte8(b8_hi) as u32,
                    ));
                }
            }
            set.ranges = ranges;
        }
    }
    Ok(set)
}

/// Compiled matcher for `skip-chars-forward` and `skip-chars-backward`.
///
/// Pure ASCII patterns without ISO C character classes compile directly on the
/// stack with zero heap allocations and no syntax-table lookup:
/// - `UntilAsciiByte(b)` covers negated single-byte scans (`"^\n"`, `"^ "`, …)
///   and runs via SIMD `memchr` / `memrchr`.
/// - `AsciiTable` covers all other pure-ASCII sets in `O(1)` per byte.
/// - `General` handles non-ASCII ranges and ISO C `[:class:]` specifications.
enum SkipCharsMatcher {
    SingleAscii(u8),
    TwoAscii(u8, u8),
    ThreeAscii(u8, u8, u8),
    UntilAsciiByte(u8),
    AsciiTable { table: [bool; 128], non_ascii: bool },
    General(SkipCharsSet),
}

impl SkipCharsMatcher {
    fn compile(buffers: &BufferManager, string: Value) -> Result<Self, Flow> {
        let Some(lisp_string) = string.as_lisp_string() else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), string],
            ));
        };
        let bytes = lisp_string.as_bytes();
        if let Some(fast) = Self::try_compile_ascii(bytes) {
            return Ok(fast);
        }
        Ok(Self::General(skip_chars_set(buffers, string)?))
    }

    /// Try to compile a pure-ASCII pattern without ISO C `[:...:]` classes on
    /// the stack. Returns `None` if any byte is `>= 0x80` or if a closed
    /// `[:...:]` token appears (which delegates to `parse_skip_chars_set` for
    /// exact class validation and matching).
    fn try_compile_ascii(bytes: &[u8]) -> Option<Self> {
        // Common 1-, 2-, and 3-byte literal specs (`" "`, `" \t"`, `" \t\n"`,
        // `"^\n"`, `"^ "`) compile without zeroing the 128-byte ASCII table.
        let is_plain_ascii = |b: u8| b < 0x80 && b != b'\\' && b != b'-' && b != b'[';
        match bytes {
            [b] if *b < 0x80 && *b != b'^' && *b != b'\\' => return Some(Self::SingleAscii(*b)),
            [b'^', b] if *b < 0x80 && *b != b'\\' => return Some(Self::UntilAsciiByte(*b)),
            [a, b] if *a != b'^' && is_plain_ascii(*a) && is_plain_ascii(*b) => {
                return Some(if a == b {
                    Self::SingleAscii(*a)
                } else {
                    Self::TwoAscii(*a, *b)
                });
            }
            [a, b, c]
                if *a != b'^' && is_plain_ascii(*a) && is_plain_ascii(*b) && is_plain_ascii(*c) =>
            {
                return Some(if a == b && b == c {
                    Self::SingleAscii(*a)
                } else if a == b {
                    Self::TwoAscii(*a, *c)
                } else if a == c || b == c {
                    Self::TwoAscii(*a, *b)
                } else {
                    Self::ThreeAscii(*a, *b, *c)
                });
            }
            _ => {}
        }
        if bytes.iter().any(|&b| b >= 0x80) {
            return None;
        }
        let mut table = [false; 128];
        let mut negate = false;
        let mut i = 0usize;
        if i < bytes.len() && bytes[i] == b'^' {
            negate = true;
            i += 1;
        }
        while i < bytes.len() {
            if bytes[i] == b'[' && bytes.get(i + 1) == Some(&b':') {
                // If closed by `:]`, fall back to general parser (handles valid
                // classes and exact `Invalid ISO C character class` error).
                let mut end = i + 2;
                while end + 1 < bytes.len() {
                    if bytes[end] == b':' && bytes[end + 1] == b']' {
                        return None;
                    }
                    end += 1;
                }
            }
            let c = if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 1;
                bytes[i]
            } else {
                bytes[i]
            };
            i += 1;
            if i + 1 < bytes.len() && bytes[i] == b'-' {
                i += 1;
                let end_c = if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    bytes[i]
                } else {
                    bytes[i]
                };
                i += 1;
                if c <= end_c {
                    for slot in &mut table[c as usize..=end_c as usize] {
                        *slot = true;
                    }
                }
            } else {
                table[c as usize] = true;
            }
        }
        if negate {
            let mut single_excluded: Option<u8> = None;
            let mut excluded_count = 0usize;
            for (idx, slot) in table.iter_mut().enumerate() {
                if *slot {
                    single_excluded = Some(idx as u8);
                    excluded_count += 1;
                }
                *slot = !*slot;
            }
            if excluded_count == 1
                && let Some(stop_byte) = single_excluded
            {
                return Some(Self::UntilAsciiByte(stop_byte));
            }
            return Some(Self::AsciiTable {
                table,
                non_ascii: true,
            });
        }
        Some(Self::AsciiTable {
            table,
            non_ascii: false,
        })
    }

    #[inline]
    fn matches_code(&self, code: u32, syntax_table: Option<SyntaxTableView>) -> bool {
        match self {
            Self::SingleAscii(target) => code == u32::from(*target),
            Self::TwoAscii(a, b) => code == u32::from(*a) || code == u32::from(*b),
            Self::ThreeAscii(a, b, c) => {
                code == u32::from(*a) || code == u32::from(*b) || code == u32::from(*c)
            }
            Self::UntilAsciiByte(stop) => code != u32::from(*stop),
            Self::AsciiTable { table, non_ascii } => {
                if code < 0x80 {
                    table[code as usize]
                } else {
                    *non_ascii
                }
            }
            Self::General(set) => {
                skip_char_matches(set, code, syntax_table.expect("general set has syntax"))
            }
        }
    }
}

#[doc(hidden)]
pub fn builtin_skip_chars_forward_2(
    buffers: &mut BufferManager,
    string: Value,
    lim: Value,
) -> EvalResult {
    let args: [Value; 2] = [string, lim];
    expect_min_args("skip-chars-forward", &args, 1)?;
    let matcher = SkipCharsMatcher::compile(buffers, args[0])?;
    let current_id = buffers.current_buffer_id().ok_or_else(no_buffer)?;
    let (start_pos, pos, limit, moved_chars) = {
        let buf = buffers.get(current_id).ok_or_else(no_buffer)?;
        let syntax_table = matches!(matcher, SkipCharsMatcher::General(_))
            .then(|| SyntaxTableView::for_buffer(buf));
        let accessible = buf.accessible_emacs_byte_region();
        let lim_byte = skip_chars_limit_byte(buffers, buf, args.get(1), accessible.end())?;
        let start_pos = buf.point_emacs_byte_pos();
        let mut pos = start_pos;
        let mut moved_chars = 0_i64;
        let limit = lim_byte.min(accessible.end());

        // Walk the text's contiguous windows (the gap sits at a character
        // boundary, so no character straddles one), decoding each character
        // once, as GNU's skip_chars walks bytes.  Two per-character buffer
        // lookups made this ~200 instructions a character against GNU's 15.
        let multibyte = buf.get_multibyte();
        let single_byte =
            !multibyte || buf.total_char_len().get() == buf.total_emacs_byte_len().get();
        while pos < limit {
            let Some((win_start, base, win_len)) = buf.contiguous_window_at(pos.get()) else {
                // A chunked backend (rope, piece tree) lends no window: step
                // one character through the accessors.
                let Some(code) = buf.char_code_after_emacs_byte_pos(pos) else {
                    break;
                };
                if !matcher.matches_code(code, syntax_table) {
                    break;
                }
                pos = pos.add_len(
                    buf.char_after_emacs_byte_len(pos)
                        .expect("char width should exist at valid point"),
                );
                moved_chars += 1;
                continue;
            };
            // SAFETY: a pure read of the window `contiguous_window_at` just
            // returned; nothing mutates the buffer until the loop ends.
            let window = unsafe { std::slice::from_raw_parts(base, win_len) };
            let end = (limit.get() - win_start).min(win_len);
            let mut off = pos.get() - win_start;
            let mut stopped = false;
            match &matcher {
                SkipCharsMatcher::SingleAscii(target) => {
                    let target = *target;
                    let start_off = off;
                    while off < end && window[off] == target {
                        off += 1;
                    }
                    moved_chars += (off - start_off) as i64;
                    if off < end {
                        stopped = true;
                    }
                }
                SkipCharsMatcher::TwoAscii(a, b) => {
                    let (a, b) = (*a, *b);
                    let start_off = off;
                    while off < end {
                        let c = window[off];
                        if c != a && c != b {
                            stopped = true;
                            break;
                        }
                        off += 1;
                    }
                    moved_chars += (off - start_off) as i64;
                }
                SkipCharsMatcher::ThreeAscii(a, b, c) => {
                    let (a, b, c) = (*a, *b, *c);
                    let start_off = off;
                    while off < end {
                        let ch = window[off];
                        if ch != a && ch != b && ch != c {
                            stopped = true;
                            break;
                        }
                        off += 1;
                    }
                    moved_chars += (off - start_off) as i64;
                }
                SkipCharsMatcher::UntilAsciiByte(stop) => {
                    let slice = &window[off..end];
                    let advance = match memchr::memchr(*stop, slice) {
                        Some(idx) => {
                            stopped = true;
                            idx
                        }
                        None => slice.len(),
                    };
                    if advance > 0 {
                        let chars = if single_byte {
                            advance
                        } else {
                            neovm_value::emacs_char::chars_in_multibyte(&slice[..advance])
                        };
                        moved_chars += chars as i64;
                        off += advance;
                    }
                }
                SkipCharsMatcher::AsciiTable { table, non_ascii } => {
                    while off < end {
                        let b = window[off];
                        if b < 0x80 {
                            if !table[b as usize] {
                                stopped = true;
                                break;
                            }
                            off += 1;
                            moved_chars += 1;
                        } else if !*non_ascii {
                            stopped = true;
                            break;
                        } else if !multibyte {
                            off += 1;
                            moved_chars += 1;
                        } else {
                            let (_, n) = neovm_value::emacs_char::string_char(&window[off..]);
                            off += n.max(1);
                            moved_chars += 1;
                        }
                    }
                }
                SkipCharsMatcher::General(char_set) => {
                    let st = syntax_table.expect("general set has syntax");
                    while off < end {
                        let (code, len) = if !multibyte || window[off] < 0x80 {
                            (window[off] as u32, 1)
                        } else {
                            let (c, n) = neovm_value::emacs_char::string_char(&window[off..]);
                            (c.code(), n)
                        };
                        if !skip_char_matches(char_set, code, st) {
                            stopped = true;
                            break;
                        }
                        off += len.max(1);
                        moved_chars += 1;
                    }
                }
            }
            pos = EmacsBytePos::new(win_start + off);
            if stopped {
                break;
            }
        }

        (start_pos, pos, limit, moved_chars)
    };

    debug_assert!(pos >= start_pos || limit <= start_pos);
    let _ = buffers.goto_buffer_emacs_byte_pos(current_id, pos);
    Ok(Value::fixnum(moved_chars))
}

/// (skip-chars-backward STRING &optional LIM)
///
/// `skip-chars-backward` as registered: fixed arity 2, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a2` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_skip_chars_backward_2(
    buffers: &mut BufferManager,
    string: Value,
    lim: Value,
) -> EvalResult {
    let args: [Value; 2] = [string, lim];
    expect_min_args("skip-chars-backward", &args, 1)?;
    let matcher = SkipCharsMatcher::compile(buffers, args[0])?;
    let current_id = buffers.current_buffer_id().ok_or_else(no_buffer)?;
    let (pos, moved_chars) = {
        let buf = buffers.get(current_id).ok_or_else(no_buffer)?;
        let syntax_table = matches!(matcher, SkipCharsMatcher::General(_))
            .then(|| SyntaxTableView::for_buffer(buf));
        let accessible = buf.accessible_emacs_byte_region();
        let limit = skip_chars_limit_byte(buffers, buf, args.get(1), accessible.start())?;
        let start_pos = buf.point_emacs_byte_pos();
        let mut pos = start_pos;
        let mut moved_chars = 0_i64;

        // As forward: the character before `pos` read from its window.
        let multibyte = buf.get_multibyte();
        let single_byte =
            !multibyte || buf.total_char_len().get() == buf.total_emacs_byte_len().get();
        while pos > limit {
            let Some((win_start, base, win_len)) = buf.contiguous_window_at(pos.get() - 1) else {
                // A chunked backend lends no window (see forward).
                let Some(code) = buf.char_code_before_emacs_byte_pos(pos) else {
                    break;
                };
                if !matcher.matches_code(code, syntax_table) {
                    break;
                }
                pos = pos.saturating_sub_len(
                    buf.char_before_emacs_byte_len(pos)
                        .expect("char width should exist before valid point"),
                );
                moved_chars -= 1;
                continue;
            };
            // SAFETY: a pure read of the window `contiguous_window_at` just
            // returned; nothing mutates the buffer until the loop ends.
            let window = unsafe { std::slice::from_raw_parts(base, win_len) };
            let floor = limit.get().max(win_start) - win_start;
            let mut off = pos.get() - win_start;
            let mut stopped = false;
            match &matcher {
                SkipCharsMatcher::SingleAscii(target) => {
                    let target = *target;
                    let start_off = off;
                    while off > floor && window[off - 1] == target {
                        off -= 1;
                    }
                    moved_chars -= (start_off - off) as i64;
                    if off > floor {
                        stopped = true;
                    }
                }
                SkipCharsMatcher::TwoAscii(a, b) => {
                    let (a, b) = (*a, *b);
                    let start_off = off;
                    while off > floor {
                        let c = window[off - 1];
                        if c != a && c != b {
                            stopped = true;
                            break;
                        }
                        off -= 1;
                    }
                    moved_chars -= (start_off - off) as i64;
                }
                SkipCharsMatcher::ThreeAscii(a, b, c) => {
                    let (a, b, c) = (*a, *b, *c);
                    let start_off = off;
                    while off > floor {
                        let ch = window[off - 1];
                        if ch != a && ch != b && ch != c {
                            stopped = true;
                            break;
                        }
                        off -= 1;
                    }
                    moved_chars -= (start_off - off) as i64;
                }
                SkipCharsMatcher::UntilAsciiByte(stop) => {
                    let slice = &window[floor..off];
                    let retreat = match memchr::memrchr(*stop, slice) {
                        Some(idx) => {
                            stopped = true;
                            slice.len() - (idx + 1)
                        }
                        None => slice.len(),
                    };
                    if retreat > 0 {
                        let chars = if single_byte {
                            retreat
                        } else {
                            neovm_value::emacs_char::chars_in_multibyte(
                                &slice[slice.len() - retreat..],
                            )
                        };
                        moved_chars -= chars as i64;
                        off -= retreat;
                    }
                }
                SkipCharsMatcher::AsciiTable { table, non_ascii } => {
                    while off > floor {
                        let mut start = off - 1;
                        let b = window[start];
                        if b < 0x80 {
                            if !table[b as usize] {
                                stopped = true;
                                break;
                            }
                            off = start;
                            moved_chars -= 1;
                        } else if !*non_ascii {
                            stopped = true;
                            break;
                        } else if !multibyte {
                            off = start;
                            moved_chars -= 1;
                        } else {
                            while start > floor && (window[start] & 0xC0) == 0x80 {
                                start -= 1;
                            }
                            off = start;
                            moved_chars -= 1;
                        }
                    }
                }
                SkipCharsMatcher::General(char_set) => {
                    let st = syntax_table.expect("general set has syntax");
                    while off > floor {
                        let mut start = off - 1;
                        if multibyte {
                            while start > 0 && (window[start] & 0xC0) == 0x80 {
                                start -= 1;
                            }
                        }
                        let code = if !multibyte || window[start] < 0x80 {
                            window[start] as u32
                        } else {
                            neovm_value::emacs_char::string_char(&window[start..off])
                                .0
                                .code()
                        };
                        if !skip_char_matches(char_set, code, st) {
                            stopped = true;
                            break;
                        }
                        off = start;
                        moved_chars -= 1;
                    }
                }
            }
            pos = EmacsBytePos::new(win_start + off);
            if stopped {
                break;
            }
        }

        debug_assert!(pos <= start_pos);
        (pos, moved_chars)
    };
    let _ = buffers.goto_buffer_emacs_byte_pos(current_id, pos);
    Ok(Value::fixnum(moved_chars))
}

// ===========================================================================
// Mark and region
// ===========================================================================

/// (region-beginning) -> integer
#[doc(hidden)]
pub fn builtin_region_beginning(buffers: &BufferManager) -> EvalResult {
    let buf = buffers.current_buffer().ok_or_else(no_buffer)?;
    let mark = buf.mark_emacs_byte_pos().ok_or_else(|| {
        signal(
            "error",
            vec![Value::string(
                "The mark is not set now, so there is no region",
            )],
        )
    })?;
    let pt = clamp_byte_to_accessible(buf, buf.point_emacs_byte_pos());
    let mark = clamp_byte_to_accessible(buf, mark);
    let start = pt.min(mark);
    Ok(Value::fixnum(byte_to_char_pos(buf, start)))
}

/// (region-end) -> integer
#[doc(hidden)]
pub fn builtin_region_end(buffers: &BufferManager) -> EvalResult {
    let buf = buffers.current_buffer().ok_or_else(no_buffer)?;
    let mark = buf.mark_emacs_byte_pos().ok_or_else(|| {
        signal(
            "error",
            vec![Value::string(
                "The mark is not set now, so there is no region",
            )],
        )
    })?;
    let pt = clamp_byte_to_accessible(buf, buf.point_emacs_byte_pos());
    let mark = clamp_byte_to_accessible(buf, mark);
    let end = pt.max(mark);
    Ok(Value::fixnum(byte_to_char_pos(buf, end)))
}

// ===========================================================================
// transient-mark-mode
// ===========================================================================
//
// The FUNCTION is not here.  GNU splits this name: the VARIABLE is C
// (DEFVAR_LISP "transient-mark-mode", src/buffer.c:5835) and the COMMAND is
// Lisp -- `(define-minor-mode transient-mark-mode ... :global t :variable
// (default-value 'transient-mark-mode))' at lisp/simple.el:7614.  The Rust
// subr was not a command at all (`commandp' nil, no `interactive-form'), took
// any number of arguments, and never ran `transient-mark-mode-hook'
// (DIVERGENCES.md 152).

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod skip_chars_matcher_tests {
    use super::*;

    #[test]
    fn ascii_fast_paths_match_general_parser_for_edge_patterns() {
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"^\n"),
            Some(SkipCharsMatcher::UntilAsciiByte(b'\n'))
        ));
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"^\\-"),
            Some(SkipCharsMatcher::UntilAsciiByte(b'-'))
        ));
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"^aa"),
            Some(SkipCharsMatcher::UntilAsciiByte(b'a'))
        ));
        // Unclosed `[:` stays ASCII table (literal `[` and `:`), while closed
        // `[:digit:]` and invalid `[:bogus:]` fall back to the general parser.
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"[:abc"),
            Some(SkipCharsMatcher::AsciiTable {
                non_ascii: false,
                ..
            })
        ));
        assert!(SkipCharsMatcher::try_compile_ascii(b"[:digit:]").is_none());
        assert!(SkipCharsMatcher::try_compile_ascii(b"[:bogus:]").is_none());
        // Non-ASCII bytes fall back to the general parser.
        assert!(SkipCharsMatcher::try_compile_ascii("aé".as_bytes()).is_none());
        // Reverse range `z-a` matches nothing; `^z-a` matches everything.
        match SkipCharsMatcher::try_compile_ascii(b"z-a") {
            Some(SkipCharsMatcher::AsciiTable { table, non_ascii }) => {
                assert!(!non_ascii);
                assert!(table.iter().all(|&b| !b));
            }
            _ => panic!("expected AsciiTable for reverse range z-a"),
        }
        match SkipCharsMatcher::try_compile_ascii(b"^z-a") {
            Some(SkipCharsMatcher::AsciiTable { table, non_ascii }) => {
                assert!(non_ascii);
                assert!(table.iter().all(|&b| b));
            }
            _ => panic!("expected AsciiTable for negated reverse range ^z-a"),
        }
        // TwoAscii and ThreeAscii fast paths; escaped literals fall through to AsciiTable.
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b" \t"),
            Some(SkipCharsMatcher::TwoAscii(b' ', b'\t'))
        ));
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"\r\n"),
            Some(SkipCharsMatcher::TwoAscii(b'\r', b'\n'))
        ));
        match SkipCharsMatcher::try_compile_ascii(b"a\\-") {
            Some(SkipCharsMatcher::AsciiTable { table, non_ascii }) => {
                assert!(!non_ascii);
                assert!(table[b'a' as usize]);
                assert!(table[b'-' as usize]);
                assert!(!table[b'\\' as usize]);
            }
            _ => panic!("expected AsciiTable for escaped dash pattern a\\-"),
        }
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b" \t\n"),
            Some(SkipCharsMatcher::ThreeAscii(b' ', b'\t', b'\n'))
        ));
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"abc"),
            Some(SkipCharsMatcher::ThreeAscii(b'a', b'b', b'c'))
        ));
        // Duplicate bytes collapse into the smaller specialized variant.
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"aa"),
            Some(SkipCharsMatcher::SingleAscii(b'a'))
        ));
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"aaa"),
            Some(SkipCharsMatcher::SingleAscii(b'a'))
        ));
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"aba"),
            Some(SkipCharsMatcher::TwoAscii(b'a', b'b'))
        ));
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"aab"),
            Some(SkipCharsMatcher::TwoAscii(b'a', b'b'))
        ));
        assert!(matches!(
            SkipCharsMatcher::try_compile_ascii(b"abb"),
            Some(SkipCharsMatcher::TwoAscii(b'a', b'b'))
        ));
    }
}
