//! `self-insert-command`: GNU `Fself_insert_command` and
//! `internal_self_insert` (src/cmds.c).

use super::*;
use crate::buffer::Buffer;
use crate::emacs_core::alloc::{RepeatCount, StringByteLen, memory_exhausted};
use crate::emacs_core::eval::bell::MacroOnBell;
use crate::emacs_core::syntax::{SyntaxClass, SyntaxTable};
use neovm_edit::emacs_core::edit_host::EditHost;
use neovm_value::emacs_char::EmacsChar;
use neovm_value::heap_types::LispString;

/// What `internal_self_insert` reports to the command, GNU's `hairy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Insertion {
    /// The insertion may join the undo group of the previous one.
    Plain,
    /// It did things that call for an undo boundary, GNU's value 2.
    NeedsUndoBoundary,
}

/// What overwriting does to the text after point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct OverwritePlan {
    chars_to_delete: usize,
    spaces_to_insert: usize,
}

/// What came of `expand-abbrev`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbbrevExpansion {
    /// It was not called, or it left the buffer alone.
    Unchanged,
    Modified,
    /// The abbrev's hook has a `no-self-insert` property.
    SuppressesInsertion,
}

/// `(self-insert-command N &optional C)`.
#[cfg(test)]
pub(crate) fn builtin_self_insert_command(eval: &mut Context, args: &[Value]) -> EvalResult {
    if args.is_empty() || args.len() > 2 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("self-insert-command"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    builtin_self_insert_command_2(eval, args[0], args.get(1).copied().unwrap_or(Value::NIL))
}

pub(crate) fn builtin_self_insert_command_2(eval: &mut Context, n: Value, c: Value) -> EvalResult {
    let count = n.as_fixnum().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("fixnump"), n],
        )
    })?;

    let c = if c.is_nil() {
        variable(eval, WellKnown::LastCommandEvent.id())
    } else {
        eval.assign_by_id(WellKnown::LastCommandEvent.id(), c);
        c
    };

    if count < 0 {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Negative repetition argument {count}"
            ))],
        ));
    }
    if count < 2 {
        eval.apply(Value::symbol(WellKnown::UndoAutoAmalgamate), vec![])?;
    }

    // Barf if the key that invoked this was not a character.
    if !c.as_fixnum().is_some_and(is_character) {
        eval.ding(MacroOnBell::Terminate)?;
        return Ok(Value::NIL);
    }
    let character = translate_for_input(eval, c);
    let insertion = internal_self_insert(eval, character, count)?;
    if insertion == Insertion::NeedsUndoBoundary {
        eval.assign_by_id(WellKnown::UndoAutoThisCommandAmalgamating.id(), Value::NIL);
    }
    eval.make_selected_frame_pointer_invisible();
    Ok(Value::NIL)
}

fn is_character(code: i64) -> bool {
    u32::try_from(code).is_ok_and(|code| code <= EmacsChar::MAX)
}

fn variable(eval: &Context, id: SymId) -> Value {
    eval.eval_symbol_by_id(id).unwrap_or(Value::NIL)
}

fn current_buffer(eval: &Context) -> Result<&Buffer, Flow> {
    eval.edit
        .buffers
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))
}

/// GNU `translate_char (Vtranslation_table_for_input, C)`, for a C that is a
/// character.
fn translate_for_input(eval: &Context, c: Value) -> EmacsChar {
    static TABLE: std::sync::LazyLock<SymId> =
        std::sync::LazyLock::new(|| intern("translation-table-for-input"));
    let code = c.as_fixnum().unwrap_or(0);
    let translated = crate::emacs_core::chartable::translate_char_with_symbols(
        &variable(eval, *TABLE),
        code,
        eval.symbol_mode(),
    );
    u32::try_from(translated)
        .ok()
        .and_then(EmacsChar::from_code)
        .unwrap_or_else(|| EmacsChar::from_code_unchecked(code as u32))
}

fn internal_self_insert(eval: &mut Context, c: EmacsChar, count: i64) -> Result<Insertion, Flow> {
    let mut insertion = Insertion::Plain;

    let mut plan = OverwritePlan::default();
    let overwrite = variable(eval, WellKnown::OverwriteMode.id());
    if overwrite.is_truthy() {
        let buf = current_buffer(eval)?;
        if buf.point_emacs_byte_pos() < buf.accessible_emacs_byte_region().end() {
            plan = overwrite_plan(eval, overwrite, c, count)?;
            insertion = Insertion::NeedsUndoBoundary;
        }
    }

    match expand_abbrev_before(eval, c)? {
        AbbrevExpansion::Unchanged => {}
        AbbrevExpansion::Modified => insertion = Insertion::NeedsUndoBoundary,
        AbbrevExpansion::SuppressesInsertion => return Ok(Insertion::Plain),
    }

    if plan.chars_to_delete > 0 {
        replace_after_point(eval, c, count, plan)?;
        neovm_edit::emacs_core::navigation::builtin_forward_char_1(eval, Value::fixnum(count))?;
    } else {
        let count = RepeatCount::try_from(count).map_err(|_| memory_exhausted())?;
        neovm_edit::emacs_core::buffer::insert_repeated_char_and_inherit(
            eval,
            c.code(),
            count.into(),
        )?;
    }

    if auto_fills_after(eval, c) && variable(eval, *AUTO_FILL_FUNCTION).is_truthy() {
        let newline = c == EmacsChar::from('\n');
        if newline {
            // The filler must see the line that the newline ends. The newline
            // is in place already, so it knows where the end will be.
            move_point(eval, PointStep::Back)?;
        }
        let filled = eval.apply(Value::symbol(WellKnown::InternalAutoFill), vec![])?;
        if newline {
            move_point(eval, PointStep::Forward)?;
        }
        if filled.is_truthy() {
            insertion = Insertion::NeedsUndoBoundary;
        }
    }

    // Run hooks for electric keys.
    let hook = EditHost::hook_symbol_by_id(eval, WellKnown::PostSelfInsertHook.id());
    if let Some(functions) =
        EditHost::hook_value_by_id(eval, hook).filter(|functions| functions.is_truthy())
    {
        crate::emacs_core::hook_runtime::run_hook_value(eval, hook, functions, &[], true)?;
    }
    Ok(insertion)
}

/// How much text the insertion of COUNT times C overwrites. There is a
/// character after point.
fn overwrite_plan(
    eval: &mut Context,
    overwrite: Value,
    c: EmacsChar,
    count: i64,
) -> Result<OverwritePlan, Flow> {
    // Overwriting in binary mode always replaces a character by C.
    if overwrite
        .as_symbol_id(eval.symbol_mode())
        .is_some_and(|mode| mode == WellKnown::OverwriteModeBinary.id())
    {
        return Ok(OverwritePlan {
            chars_to_delete: usize::try_from(count).unwrap_or(0),
            spaces_to_insert: 0,
        });
    }

    // In textual mode a newline is inserted in the usual way, and so is any
    // character at the end of a line.
    let (position, point, next) = {
        let buf = current_buffer(eval)?;
        let position = buf.point_emacs_byte_pos();
        (
            position,
            buf.point_char_pos(),
            buf.char_code_at_emacs_byte_pos(position),
        )
    };
    const NEWLINE: u32 = b'\n' as u32;
    if c.code() == NEWLINE || next == Some(NEWLINE) {
        return Ok(OverwritePlan::default());
    }
    let width = neovm_text::encoding::builtin_char_width_in_context(
        eval,
        &[Value::fixnum(i64::from(c.code()))],
    )?
    .as_fixnum()
    .unwrap_or(0);
    if width == 0 {
        return Ok(OverwritePlan::default());
    }
    let column = neovm_edit::emacs_core::indent::current_column(eval)?
        .as_fixnum()
        .unwrap_or(0);
    // The column where point should be after the insertion.
    let Some(target) = count
        .checked_mul(width)
        .and_then(|columns| columns.checked_add(column))
        .filter(|target| *target <= Value::MOST_POSITIVE_FIXNUM)
    else {
        return Ok(OverwritePlan::default());
    };

    // Try to move there. The column that is reached is greater when TARGET is
    // in the middle of a character of several columns.
    let reached =
        neovm_edit::emacs_core::indent::move_to_column(eval, Value::fixnum(target), Value::NIL)?
            .as_fixnum()
            .unwrap_or(target);
    let mut plan = OverwritePlan::default();
    let buffer_id = {
        let buf = current_buffer(eval)?;
        plan.chars_to_delete = buf.point_char_pos().get().saturating_sub(point.get());
        if reached > target {
            // This deletes too many columns. Fill them with spaces, so that
            // the rest of the text does not move, but keep a tab whole.
            if buf
                .char_before_emacs_byte_pos(buf.point_emacs_byte_pos())
                .is_some_and(|ch| ch == '\t')
            {
                plan.chars_to_delete = plan.chars_to_delete.saturating_sub(1);
            } else {
                plan.spaces_to_insert = usize::try_from(reached - target).unwrap_or(0);
            }
        }
        buf.id()
    };
    let _ = eval
        .edit
        .buffers
        .goto_buffer_emacs_byte_pos(buffer_id, position);
    Ok(plan)
}

/// Call `expand-abbrev` when C ends the word before point.
fn expand_abbrev_before(eval: &mut Context, c: EmacsChar) -> Result<AbbrevExpansion, Flow> {
    if variable(eval, WellKnown::AbbrevMode.id()).is_nil() {
        return Ok(AbbrevExpansion::Unchanged);
    }
    let ticks = {
        let buf = current_buffer(eval)?;
        if !ends_word_before_point(buf, c) {
            return Ok(AbbrevExpansion::Unchanged);
        }
        (buf.id(), buf.modified_tick())
    };
    let expanded = eval.apply(Value::symbol(WellKnown::ExpandAbbrev), vec![])?;

    // The abbrev's symbol has its hook as its function definition.
    let symbol_mode = eval.symbol_mode();
    let suppressed = expanded
        .as_symbol_id(symbol_mode)
        .filter(|_| expanded.is_truthy())
        .and_then(|abbrev| eval.obarray().symbol_function_id(abbrev))
        .filter(|hook| hook.is_truthy())
        .and_then(|hook| hook.as_symbol_id(symbol_mode))
        .and_then(|hook| {
            eval.obarray()
                .get_property_id(hook, WellKnown::NoSelfInsert.id())
        })
        .is_some_and(|property| property.is_truthy());
    if suppressed {
        return Ok(AbbrevExpansion::SuppressesInsertion);
    }
    let buf = current_buffer(eval)?;
    Ok(if (buf.id(), buf.modified_tick()) == ticks {
        AbbrevExpansion::Unchanged
    } else {
        AbbrevExpansion::Modified
    })
}

fn ends_word_before_point(buf: &Buffer, c: EmacsChar) -> bool {
    let point = buf.point_emacs_byte_pos();
    if buf.get_read_only() || point <= buf.accessible_emacs_byte_region().start() {
        return false;
    }
    let table = SyntaxTable::for_buffer(buf);
    let is_word = |c: EmacsChar| table.char_syntax_code(c.code()) == SyntaxClass::Word;
    let previous = buf
        .char_before_emacs_byte_len(point)
        .and_then(|len| buf.char_code_at_emacs_byte_pos(point.saturating_sub_len(len)))
        .and_then(|code| {
            if buf.get_multibyte() {
                EmacsChar::from_code(code)
            } else {
                u8::try_from(code).ok().map(EmacsChar::from_unibyte_byte)
            }
        });
    !is_word(c) && previous.is_some_and(is_word)
}

/// GNU's `replace_range` call: put COUNT times C, and the spaces of PLAN, in
/// the place of the characters after point.
fn replace_after_point(
    eval: &mut Context,
    c: EmacsChar,
    count: i64,
    plan: OverwritePlan,
) -> Result<(), Flow> {
    let count = RepeatCount::try_from(count).map_err(|_| memory_exhausted())?;
    let (buffer_id, range, unit) = {
        let buf = current_buffer(eval)?;
        // GNU: a character below 256 in a unibyte buffer stands for its byte.
        let unit = match u8::try_from(c.code()) {
            Ok(byte) if !buf.get_multibyte() => EmacsChar::from_unibyte_byte(byte),
            _ => c,
        };
        let from = buf.point_char_pos();
        let to = from
            .add_len(crate::buffer::CharLen::new(plan.chars_to_delete))
            .min(buf.accessible_char_region().end());
        (
            buf.id(),
            crate::buffer::EmacsByteRange::new(
                buf.point_emacs_byte_pos(),
                buf.char_pos_to_emacs_byte_pos_clamped(to),
            ),
            unit.to_emacs_bytes(),
        )
    };
    let mut bytes = StringByteLen::repeated(unit.len(), count, plan.spaces_to_insert)?
        .reserved_text()?
        .into_bytes();
    for _ in 0..usize::from(count) {
        bytes.extend_from_slice(&unit);
    }
    bytes.resize(bytes.len() + plan.spaces_to_insert, b' ');
    crate::emacs_core::editfns::replace_buffer_emacs_byte_range_and_inherit(
        eval,
        buffer_id,
        range,
        &LispString::from_emacs_bytes(bytes),
    )
}

/// Whether C makes `auto-fill-mode` fill the line.
fn auto_fills_after(eval: &Context, c: EmacsChar) -> bool {
    let table = variable(eval, WellKnown::AutoFillChars.id());
    if crate::emacs_core::chartable::is_char_table(&table) {
        return crate::emacs_core::chartable::ct_lookup_with_symbols(
            &table,
            i64::from(c.code()),
            eval.symbol_mode(),
        )
        .is_ok_and(|value| value.is_truthy());
    }
    c == EmacsChar::from(' ') || c == EmacsChar::from('\n')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointStep {
    Back,
    /// Not past the end, in case the auto-fill function is strange.
    Forward,
}

/// Move point over the newline that was inserted.
fn move_point(eval: &mut Context, step: PointStep) -> Result<(), Flow> {
    let buf = current_buffer(eval)?;
    let region = buf.accessible_emacs_byte_region();
    let point = buf.point_emacs_byte_pos();
    let target = match step {
        PointStep::Back if point > region.start() => buf
            .char_before_emacs_byte_len(point)
            .map(|len| point.saturating_sub_len(len)),
        PointStep::Forward if point < region.end() => buf
            .char_after_emacs_byte_len(point)
            .map(|len| point.add_len(len)),
        PointStep::Back | PointStep::Forward => None,
    };
    let buffer_id = buf.id();
    if let Some(target) = target {
        let _ = eval
            .edit
            .buffers
            .goto_buffer_emacs_byte_pos(buffer_id, target);
    }
    Ok(())
}
