//! `describe-vector` and `help--describe-vector`: the two entries of GNU
//! `describe_vector` (`src/keymap.c:3128-3330`).
//!
//! The walk is the same for both. What differs is what the vector is, and that
//! is what [`Described`] says.

use super::*;
use crate::emacs_core::eval::Context;
use neovm_edit::emacs_core::buffer::builtin_insert;
use neovm_edit::emacs_core::textprop::builtin_add_text_properties_4;
use neovm_value::error::{expect_args, expect_args_range};
use neovm_value::heap_types::LispString;
use neovm_value::tagged::SymbolMode;

/// GNU `MAX_5_BYTE_CHAR + 1` (`src/character.h`): where the walk over a
/// char-table goes from ordinary characters to raw 8-bit ones.
const CHAR_TABLE_STOP: i64 = 0x3F_FF80;
/// GNU `MAX_CHAR + 1`.
const CHAR_TABLE_END: i64 = 0x40_0000;

/// What the described vector is.
#[derive(Clone, Copy)]
enum Described {
    /// Any vector or char-table. Its indices are plain keys, and every value
    /// goes to a column of its own on a line of its own.
    Vector,
    /// An element of a keymap. Its indices are keys under a prefix, and
    /// DESCRIBER writes the whole rest of the line.
    KeymapElement(KeymapContext),
}

/// What `help--describe-vector` knows about the keymap around the vector.
#[derive(Clone, Copy)]
struct KeymapContext {
    /// The keys that lead to the keymap.
    prefix: Value,
    /// Whether commands with a `suppress-keymap` property are left out.
    suppressed: SuppressedCommands,
    /// The keymaps that shadow this one.
    shadow: Value,
    /// The keymap that the vector is in, or nil.
    entire_map: Value,
    /// What to do with a key that `shadow` binds to something else.
    shadowed_keys: ShadowedKeys,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SuppressedCommands {
    Described,
    LeftOut,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShadowedKeys {
    LeftOut,
    Mentioned,
}

/// What a keymap says about one of its keys.
enum KeyStatus {
    /// The definition is not the one in effect, and the row is left out.
    LeftOut,
    Described {
        /// What the shadowing maps bind the key to, nil when nothing. It may be
        /// the definition itself.
        shadowed_by: Value,
        /// Whether the row says that the key is shadowed.
        note: ShadowNote,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShadowNote {
    None,
    CurrentlyShadowed,
}

/// The vector in its two shapes, checked once.
#[derive(Clone, Copy)]
enum Elements {
    Vector(Value),
    CharTable(Value),
}

impl Elements {
    /// GNU `CHECK_VECTOR_OR_CHAR_TABLE`.
    fn check(vector: Value) -> Result<Self, Flow> {
        if super::chartable::is_char_table(&vector) {
            Ok(Self::CharTable(vector))
        } else if vector.is_vector() {
            Ok(Self::Vector(vector))
        } else {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("vector-or-char-table-p"), vector],
            ))
        }
    }

    /// The first stop of the walk, and its end.
    fn bounds(self) -> (i64, i64) {
        match self {
            Self::CharTable(_) => (CHAR_TABLE_STOP, CHAR_TABLE_END),
            Self::Vector(vector) => {
                let len = vector.as_vector_data().map_or(0, |data| data.len() as i64);
                (len, len)
            }
        }
    }

    /// The value at `index`, and the last index before `stop` that the table
    /// itself stores together with it.
    fn at(self, index: i64, stop: i64, symbol_mode: SymbolMode) -> Result<(Value, i64), Flow> {
        match self {
            Self::Vector(vector) => Ok((Self::slot(vector, index), index)),
            Self::CharTable(table) => {
                let (value, _, last) =
                    super::chartable::char_table_own_ref_and_range(&table, index, symbol_mode)?;
                Ok((value, last.min(stop - 1).max(index)))
            }
        }
    }

    /// A vector slot. DESCRIBER may not shorten a vector, so the index stays
    /// valid through the walk.
    fn slot(vector: Value, index: i64) -> Value {
        vector
            .as_vector_data()
            .map_or(Value::NIL, |data| data.at(index as usize))
    }
}

/// `(describe-vector VECTOR &optional DESCRIBER)`
#[doc(hidden)]
pub fn builtin_describe_vector(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("describe-vector", args, 1, 2)?;
    let describer = args
        .get(1)
        .copied()
        .filter(|describer| !describer.is_nil())
        .unwrap_or_else(|| Value::symbol("princ"));
    describe_vector_in_current_buffer(eval, args[0], describer, Described::Vector)
}

/// `(help--describe-vector VECTOR PREFIX DESCRIBER PARTIAL SHADOW ENTIRE-MAP
/// MENTION-SHADOW)`
#[doc(hidden)]
pub fn builtin_help_describe_vector(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("help--describe-vector", args, 7)?;
    let element = KeymapContext {
        prefix: args[1],
        suppressed: if args[3].is_nil() {
            SuppressedCommands::Described
        } else {
            SuppressedCommands::LeftOut
        },
        shadow: args[4],
        entire_map: args[5],
        shadowed_keys: if args[6].is_nil() {
            ShadowedKeys::LeftOut
        } else {
            ShadowedKeys::Mentioned
        },
    };
    describe_vector_in_current_buffer(eval, args[0], args[2], Described::KeymapElement(element))
}

/// The part that both primitives share: `standard-output` is the current buffer
/// while DESCRIBER runs.
fn describe_vector_in_current_buffer(
    eval: &mut Context,
    vector: Value,
    describer: Value,
    described: Described,
) -> EvalResult {
    let count = eval.specpdl.len();
    let buffer = eval
        .edit
        .buffers
        .current_buffer_id()
        .map_or(Value::NIL, Value::make_buffer);
    eval.try_specbind_or_unwind_to(count, intern("standard-output"), buffer)?;
    let result = describe_vector(eval, vector, describer, described);
    eval.unbind_to_with_result(count, result.map(|()| Value::NIL))
}

/// GNU `describe_vector` (`src/keymap.c:3128-3330`). Its `elt_prefix` is left
/// out: both callers pass values that keep it nil.
fn describe_vector(
    eval: &mut Context,
    vector: Value,
    describer: Value,
    described: Described,
) -> Result<(), Flow> {
    let elements = Elements::check(vector)?;
    let (mut stop, end) = elements.bounds();
    // GNU presents every key through one vector, so that it does not make one
    // for each element.
    let key = Value::vector(vec![Value::NIL]);
    eval.push_specpdl_root(vector);
    eval.push_specpdl_root(describer);
    eval.push_specpdl_root(key);
    if let Described::KeymapElement(element) = described {
        eval.push_specpdl_root(element.prefix);
        eval.push_specpdl_root(element.shadow);
        eval.push_specpdl_root(element.entire_map);
    }

    let mut first_row = true;
    let mut index = 0;
    loop {
        eval.maybe_quit()?;
        if index == stop {
            if index == end {
                break;
            }
            stop = end;
        }
        let row_roots = eval.save_specpdl_roots();
        let row = Row {
            elements,
            start: index,
            stop,
            key,
            describer,
        };
        let last = row.describe(eval, described, &mut first_row)?;
        eval.restore_specpdl_roots(row_roots);
        index = last + 1;
    }

    if let Elements::CharTable(table) = elements {
        let default = super::chartable::char_table_default(&table);
        if !default.is_nil() {
            insert_text(eval, "default")?;
            describe_element(eval, described, describer, default)?;
        }
    }
    Ok(())
}

/// One step of the walk: the row that starts at `start`, if there is one.
struct Row {
    elements: Elements,
    start: i64,
    stop: i64,
    key: Value,
    describer: Value,
}

impl Row {
    /// Insert the row, and return the last index that it covers.
    fn describe(
        &self,
        eval: &mut Context,
        described: Described,
        first_row: &mut bool,
    ) -> Result<i64, Flow> {
        let symbol_mode = eval.symbol_mode();
        let (value, mut last) = self.elements.at(self.start, self.stop, symbol_mode)?;
        let definition = super::keymap::get_keyelt_runtime(eval, value, false)?;
        if definition.is_nil() {
            return Ok(last);
        }
        eval.push_specpdl_root(definition);

        let (shadowed_by, note) = match described {
            Described::Vector => (Value::NIL, ShadowNote::None),
            Described::KeymapElement(element) => {
                self.set_key(self.start);
                match element.key_status(eval, self.key, definition)? {
                    KeyStatus::LeftOut => return Ok(last),
                    KeyStatus::Described { shadowed_by, note } => (shadowed_by, note),
                }
            }
        };
        eval.push_specpdl_root(shadowed_by);

        if std::mem::take(first_row) {
            insert_text(eval, "\n")?;
        }
        self.insert_key(eval, described, self.start)?;

        last = match (self.elements, described) {
            (Elements::Vector(vector), _) => {
                self.last_equal_element(eval, vector, last, definition)?
            }
            (Elements::CharTable(_), Described::Vector) => last,
            (Elements::CharTable(_), Described::KeymapElement(element)) => {
                self.last_key_shadowed_alike(eval, element.shadow, shadowed_by, definition, last)?
            }
        };
        if last != self.start {
            insert_text(eval, " .. ")?;
            self.insert_key(eval, described, last)?;
        }

        describe_element(eval, described, self.describer, definition)?;
        if note == ShadowNote::CurrentlyShadowed {
            insert_shadow_note(eval, shadowed_by)?;
        }
        Ok(last)
    }

    fn set_key(&self, index: i64) {
        self.key.set_vector_slot(0, Value::fixnum(index));
    }

    /// GNU `describe_key_maybe_fontify`, with the insertion.
    fn insert_key(&self, eval: &mut Context, described: Described, index: i64) -> Result<(), Flow> {
        self.set_key(index);
        let symbol_mode = eval.symbol_mode();
        let description = match described {
            Described::Vector => super::keymaps::builtin_key_description(&[self.key], symbol_mode)?,
            Described::KeymapElement(element) => {
                let description = super::keymaps::builtin_key_description(
                    &[self.key, element.prefix],
                    symbol_mode,
                )?;
                let length = description
                    .as_lisp_string()
                    .map_or(0, |string| string.schars());
                builtin_add_text_properties_4(
                    eval,
                    Value::fixnum(0),
                    Value::fixnum(length as i64),
                    Value::list(vec![
                        Value::symbol("font-lock-face"),
                        Value::symbol("help-key-binding"),
                    ]),
                    description,
                )?;
                description
            }
        };
        builtin_insert(eval, &[description])?;
        Ok(())
    }

    /// The last of the consecutive vector elements with the same definition.
    fn last_equal_element(
        &self,
        eval: &mut Context,
        vector: Value,
        mut last: i64,
        definition: Value,
    ) -> Result<i64, Flow> {
        while last + 1 < self.stop {
            let next = Elements::slot(vector, last + 1);
            let next = super::keymap::get_keyelt_runtime(eval, next, false)?;
            if next.is_nil() || !equal_value(&next, &definition, 0) {
                break;
            }
            last += 1;
        }
        Ok(last)
    }

    /// Cut a char-table range before the first key that is shadowed in another
    /// way than its first key (bug#9293).
    fn last_key_shadowed_alike(
        &self,
        eval: &mut Context,
        shadow: Value,
        shadowed_by: Value,
        definition: Value,
        last: i64,
    ) -> Result<i64, Flow> {
        // Without shadowing maps no key is shadowed.
        if shadow.is_nil() {
            return Ok(last);
        }
        let symbol_mode = eval.symbol_mode();
        let check = eval
            .builtin_var_value_by_name("describe-bindings-check-shadowing-in-ranges")
            .unwrap_or(Value::NIL);
        if check.is_nil()
            || (check.is_symbol_named("ignore-self-insert", symbol_mode)
                && definition.is_symbol_named("self-insert-command", symbol_mode))
        {
            return Ok(last);
        }
        for index in self.start + 1..=last {
            self.set_key(index);
            let binding = shadow_lookup(eval, shadow, self.key)?;
            if !equal_value(&binding, &shadowed_by, 0) {
                return Ok(index - 1);
            }
        }
        Ok(last)
    }
}

impl KeymapContext {
    /// Whether the definition that the vector has for KEY is described.
    fn key_status(
        self,
        eval: &mut Context,
        key: Value,
        definition: Value,
    ) -> Result<KeyStatus, Flow> {
        let symbol_mode = eval.symbol_mode();
        if self.suppressed == SuppressedCommands::LeftOut
            && let Some(name) = definition.as_symbol_name(symbol_mode)
            && eval
                .obarray()
                .get_property(name, "suppress-keymap")
                .is_some_and(|value| value.is_truthy())
        {
            return Ok(KeyStatus::LeftOut);
        }

        let mut shadowed_by = Value::NIL;
        let mut note = ShadowNote::None;
        if !self.shadow.is_nil() {
            shadowed_by = shadow_lookup(eval, self.shadow, key)?;
            if !shadowed_by.is_nil() && !same_object(shadowed_by, definition, symbol_mode) {
                match self.shadowed_keys {
                    ShadowedKeys::LeftOut => return Ok(KeyStatus::LeftOut),
                    ShadowedKeys::Mentioned => note = ShadowNote::CurrentlyShadowed,
                }
            }
        }

        // An earlier definition in the same keymap hides this one.
        if !self.entire_map.is_nil() {
            eval.push_specpdl_root(shadowed_by);
            let effective =
                super::keymaps::builtin_lookup_key(eval, &[self.entire_map, key, Value::T])?;
            if !same_object(effective, definition, symbol_mode) {
                return Ok(KeyStatus::LeftOut);
            }
        }
        Ok(KeyStatus::Described { shadowed_by, note })
    }
}

/// GNU `EQ`.
fn same_object(left: Value, right: Value, symbol_mode: SymbolMode) -> bool {
    eq_value_swp(&left, &right, symbol_mode == SymbolMode::Positioned)
}

/// GNU `shadow_lookup (SHADOW, KEY, Qt, 0)` (`src/keymap.c`): a key that is too
/// long for the maps has no binding there.
fn shadow_lookup(eval: &mut Context, shadow: Value, key: Value) -> EvalResult {
    let binding = super::keymaps::builtin_lookup_key(eval, &[shadow, key, Value::T])?;
    Ok(match binding.as_fixnum() {
        Some(position) if position >= 0 => Value::NIL,
        _ => binding,
    })
}

/// GNU `describe_vector_princ` and `describe_vector_basic`
/// (`src/keymap.c:3028-3040`).
fn describe_element(
    eval: &mut Context,
    described: Described,
    describer: Value,
    element: Value,
) -> Result<(), Flow> {
    match described {
        Described::Vector => {
            neovm_edit::emacs_core::indent::indent_to(eval, Value::fixnum(16), Value::fixnum(1))?;
            eval.apply(describer, vec![element])?;
            super::builtin_terpri(eval, &[])?;
        }
        Described::KeymapElement(_) => {
            eval.apply(describer, vec![element])?;
        }
    }
    Ok(())
}

/// Say on the row that DESCRIBER just ended what shadows its key.
fn insert_shadow_note(eval: &mut Context, shadowed_by: Value) -> Result<(), Flow> {
    move_point(eval, -1);
    let note = match shadowed_by.as_symbol_id(eval.symbol_mode()) {
        Some(symbol) => {
            let mut bytes = b"  (currently shadowed by `".to_vec();
            bytes
                .extend_from_slice(neovm_value::intern::resolve_sym_lisp_string(symbol).as_bytes());
            bytes.extend_from_slice(b"')");
            LispString::from_emacs_bytes(bytes)
        }
        // Could be a keymap, a lambda, or a keyboard macro.
        None => LispString::from_utf8("  (currently shadowed)"),
    };
    builtin_insert(eval, &[Value::heap_string(note)])?;
    move_point(eval, 1);
    Ok(())
}

/// GNU `SET_PT (PT + OFFSET)`, held inside the accessible part.
fn move_point(eval: &mut Context, offset: i64) {
    if let Some(buffer) = eval.edit.buffers.current_buffer_mut() {
        let position = buffer.point_lisp_char_pos().as_i64() + offset;
        let position = buffer
            .lisp_pos_to_accessible_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(position));
        buffer.goto_emacs_byte_pos(position);
    }
}

fn insert_text(eval: &mut Context, text: &str) -> Result<(), Flow> {
    builtin_insert(eval, &[Value::string(text)])?;
    Ok(())
}
