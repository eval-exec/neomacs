//! Character category tables.
//!
//! GNU Emacs stores category semantics on category-table char-tables:
//! - the char-table contents are category-set bool-vectors
//! - extra slot 0 stores the category docstring vector
//! - the current buffer's `category-table` slot selects the active table
//!
//! NeoVM now mirrors that ownership model instead of routing semantics
//! through a parallel Rust-side manager.

use neovm_value::error::LispCondition;
use neovm_value::error::{expect_args, expect_max_args, expect_min_args};
use neovm_value::tagged::SymbolMode;
use std::cell::{Cell, RefCell};

use crate::emacs_core::text_host::TextHost;

use neovm_value::boolvec::{self, BoolVectorView};
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::value::{HashTableTest, Value, ValueKind};

thread_local! {
    static STANDARD_CATEGORY_TABLE_OBJECT: RefCell<Option<Value>> = const { RefCell::new(None) };
    static STANDARD_CATEGORY_TABLE_HEAP: Cell<usize> = const { Cell::new(0) };
}

#[doc(hidden)]
pub mod retirement;

/// GNU `syms_of_category` (src/category.c:442-500): the two word-boundary
/// category lists are DEFVAR_LISP specials. Without the special flag a
/// lexical-binding `let` of them lands in the lexenv, invisible to the
/// internal `find_symbol_value` reads the regexp matcher performs.
pub fn register_bootstrap_vars(obarray: &mut neovm_value::symbol::Obarray) {
    obarray.seed_value("word-combining-categories", Value::NIL);
    obarray.make_special("word-combining-categories");
    obarray.seed_value("word-separating-categories", Value::NIL);
    obarray.make_special("word-separating-categories");
}

pub fn reset_category_thread_locals() {
    STANDARD_CATEGORY_TABLE_OBJECT.with(|slot| *slot.borrow_mut() = None);
    STANDARD_CATEGORY_TABLE_HEAP.with(|owner| {
        owner.set(neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0))
    });
}

#[doc(hidden)]
pub fn restore_standard_category_table_object(table: Value) {
    STANDARD_CATEGORY_TABLE_OBJECT.with(|slot| *slot.borrow_mut() = Some(table));
    STANDARD_CATEGORY_TABLE_HEAP.with(|owner| {
        owner.set(neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0))
    });
}

pub fn collect_category_gc_roots(roots: &mut Vec<Value>, heap_identity: usize) {
    if STANDARD_CATEGORY_TABLE_HEAP.with(Cell::get) != heap_identity {
        return;
    }
    STANDARD_CATEGORY_TABLE_OBJECT.with(|slot| {
        if let Some(v) = *slot.borrow() {
            roots.push(v);
        }
    });
}

// Phase 10D holdout 4: per-buffer category table char-table now lives in
// `Buffer::slots[BUFFER_SLOT_CATEGORY_TABLE.index()]`, mirroring GNU's
// `BVAR(buf, category_table)` storage. The slot is non-Lisp-visible
// (`install_as_forwarder: false`); the symbol `category-table` continues
// to signal void-variable as in GNU. Reads/writes happen exclusively
// through `(category-table)` / `(set-category-table)`.
const CATEGORY_DOCSTRING_SLOT: i64 = 0;
const CATEGORY_SET_HASH_SLOT: i64 = 1;
const CATEGORY_DOCSTRING_COUNT: usize = 95;
const CATEGORY_MIN: i64 = 0x20;
const CATEGORY_MAX: i64 = 0x7e;

fn is_category_letter(ch: char) -> bool {
    (CATEGORY_MIN as u8 as char..=CATEGORY_MAX as u8 as char).contains(&ch)
}

/// GNU's `CHECK_CATEGORY` (category.h): a category must be a fixnum in the
/// printable ASCII range `0x20..=0x7E`; otherwise signal
/// `(wrong-type-argument categoryp VALUE)`.
fn check_category(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(c) if (CATEGORY_MIN..=CATEGORY_MAX).contains(&c) => Ok(c),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("categoryp"), *value],
        )),
    }
}

fn extract_char_opt(value: &Value, _fn_name: &str) -> Result<Option<char>, Flow> {
    match value.kind() {
        ValueKind::Fixnum(c) => Ok(neovm_value::emacs_char::character_code_to_rust_char(c)),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), *value],
        )),
    }
}

fn extract_char(value: &Value, fn_name: &str) -> Result<char, Flow> {
    extract_char_opt(value, fn_name)?.ok_or_else(|| {
        signal(
            "error",
            vec![Value::string(format!(
                "{}: Invalid character code",
                fn_name
            ))],
        )
    })
}

fn extract_char_code(value: &Value, _fn_name: &str) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(c) => Ok(c),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), *value],
        )),
    }
}

fn make_empty_category_set() -> EvalResult {
    super::chartable::builtin_make_bool_vector(vec![Value::fixnum(128), Value::NIL])
}

/// GNU `copy_category_set`: `Fcopy_sequence` of the bool-vector.
fn copy_category_set(value: &Value) -> EvalResult {
    boolvec::copy_bool_vector(value).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("categorysetp"), *value],
        )
    })
}

fn category_set_hash(table: Value) -> Result<Value, Flow> {
    let hash_slot = super::chartable::builtin_char_table_extra_slot(vec![
        table,
        Value::fixnum(CATEGORY_SET_HASH_SLOT),
    ])?;
    if hash_slot.is_nil() {
        let hash = Value::hash_table(HashTableTest::Equal);
        super::chartable::builtin_set_char_table_extra_slot(vec![
            table,
            Value::fixnum(CATEGORY_SET_HASH_SLOT),
            hash,
        ])?;
        Ok(hash)
    } else {
        Ok(hash_slot)
    }
}

fn intern_category_set(table: Value, category_set: Value) -> EvalResult {
    let hash = category_set_hash(table)?;
    let Some(hash_ref) = hash.as_hash_table() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), hash],
        ));
    };
    if let Some(existing) = hash_ref
        .data
        .key_by_value(category_set, hash_ref.test, false)
    {
        return Ok(*existing);
    }
    let _ = hash.with_hash_table_mut(|hash_table| {
        hash_table.insert_value_unchecked(category_set, Value::NIL);
    });
    Ok(category_set)
}

/// A category set's bits, when it is one (a 128-bit bool-vector).
fn category_set_bits(category_set: &Value) -> Option<u128> {
    match boolvec::bool_vector_u128(category_set)? {
        (128, bits) => Some(bits),
        _ => None,
    }
}

#[doc(hidden)]
pub fn category_bit_runs_in_table(table: Value) -> Option<Vec<(u32, u32, u128)>> {
    category_bit_runs_in_table_masked(table, u128::MAX)
}

#[doc(hidden)]
pub fn category_bit_runs_in_table_masked(
    table: Value,
    bit_mask: u128,
) -> Option<Vec<(u32, u32, u128)>> {
    neovm_value::chartab::char_table_category_bit_runs(table, bit_mask)
}

fn make_category_set_from_bits(bits: u128) -> Value {
    boolvec::bool_vector_from_u128(128, bits)
}

fn intern_category_set_bits(table: Value, bits: u128) -> EvalResult {
    let hash = category_set_hash(table)?;
    let Some(hash_ref) = hash.as_hash_table() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), hash],
        ));
    };
    let words = [bits as u64, (bits >> 64) as u64];
    if let Some(existing) = hash_ref.key_by_bool_vector_words(128, &words) {
        return Ok(*existing);
    }

    let category_set = make_category_set_from_bits(bits);
    let _ = hash.with_hash_table_mut(|hash_table| {
        hash_table.insert_value_unchecked(category_set, Value::NIL);
    });
    Ok(category_set)
}

fn category_set_with_member(
    table: Value,
    existing: Value,
    category: char,
    present: bool,
) -> EvalResult {
    if let Some(bits) = category_set_bits(&existing) {
        let bit = 1_u128 << (category as u32);
        let updated_bits = if present { bits | bit } else { bits & !bit };
        return intern_category_set_bits(table, updated_bits);
    }

    let updated = copy_category_set(&existing)?;
    set_category_set_member(&updated, category, present)?;
    intern_category_set(table, updated)
}

fn is_category_table_value_with_symbols(value: &Value, mode: SymbolMode) -> Result<bool, Flow> {
    let is_char_table = super::chartable::builtin_char_table_p(vec![*value])?;
    if !is_char_table.is_truthy() {
        return Ok(false);
    }
    let subtype = super::chartable::builtin_char_table_subtype(vec![*value])?;
    Ok(subtype.is_symbol_named("category-table", mode))
}

fn make_category_table_object() -> EvalResult {
    let default = make_empty_category_set()?;
    let table = super::chartable::make_char_table_with_extra_slots(
        Value::symbol("category-table"),
        default,
        2,
    );
    super::chartable::builtin_set_char_table_extra_slot(vec![
        table,
        Value::fixnum(CATEGORY_DOCSTRING_SLOT),
        Value::vector(vec![Value::NIL; CATEGORY_DOCSTRING_COUNT]),
    ])?;
    super::chartable::builtin_set_char_table_extra_slot(vec![
        table,
        Value::fixnum(CATEGORY_SET_HASH_SLOT),
        Value::NIL,
    ])?;
    Ok(table)
}

#[doc(hidden)]
pub fn ensure_standard_category_table_object() -> EvalResult {
    STANDARD_CATEGORY_TABLE_OBJECT.with(|slot| {
        if let Some(table) = slot.borrow().as_ref() {
            return Ok(*table);
        }

        let table = make_category_table_object()?;
        *slot.borrow_mut() = Some(table);
        STANDARD_CATEGORY_TABLE_HEAP.with(|owner| {
            owner.set(neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0))
        });
        Ok(table)
    })
}

fn copy_category_run_value(
    effective: Value,
    mode: SymbolMode,
    prev_run: &mut Option<(Value, Value)>,
) -> EvalResult {
    if let Some((prev_src, prev_dst)) = *prev_run
        && neovm_value::value::eq_value_swp(&prev_src, &effective, mode == SymbolMode::Positioned)
    {
        return Ok(prev_dst);
    }
    let copied = neovm_value::sequence_copy::copy_sequence_with_symbols(effective, mode)?;
    *prev_run = Some((effective, copied));
    Ok(copied)
}

fn copy_category_sub_char_table_in_place(
    sub: Value,
    copy_defalt: Value,
    mode: SymbolMode,
    prev_run: &mut Option<(Value, Value)>,
) -> Result<(), Flow> {
    let len = sub
        .as_sub_char_table_obj()
        .map(|s| s.contents.len())
        .unwrap_or(0);
    for idx in 0..len {
        let slot = sub
            .as_sub_char_table_obj()
            .and_then(|s| s.contents.get(idx).copied())
            .unwrap_or(Value::NIL);
        if slot.as_sub_char_table_obj().is_some() {
            copy_category_sub_char_table_in_place(slot, copy_defalt, mode, prev_run)?;
        } else {
            let effective = if slot.is_nil() { copy_defalt } else { slot };
            if effective.is_nil() {
                *prev_run = None;
            } else {
                let copied = copy_category_run_value(effective, mode, prev_run)?;
                let _ = sub.with_sub_char_table_mut(|s| {
                    s.set_contents(idx, copied);
                });
            }
        }
    }
    Ok(())
}

fn category_table_ascii_slot(table: Value) -> Value {
    let Some(obj) = table.as_char_table_obj() else {
        return Value::NIL;
    };
    let mut sub = obj.content(0).unwrap_or(Value::NIL);
    let Some(d1) = sub.as_sub_char_table_obj() else {
        return sub;
    };
    sub = d1.contents.first().copied().unwrap_or(Value::NIL);
    let Some(d2) = sub.as_sub_char_table_obj() else {
        return sub;
    };
    d2.contents.first().copied().unwrap_or(Value::NIL)
}

fn deep_copy_category_table_with_symbols(source: &Value, mode: SymbolMode) -> EvalResult {
    if !is_category_table_value_with_symbols(source, mode)? {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("category-table-p"), *source],
        ));
    }

    // GNU `copy_category_table` (`src/category.c:218-230`):
    // 1. `copy_char_table` (`src/chartab.c:186-207`) duplicates the contents
    //    tree, default, parent, purpose, ascii cache, and extra slots.
    let copy =
        neovm_value::chartab::copy_char_table_with_symbols(*source, mode).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("category-table-p"), *source],
            )
        })?;

    // 2. Copy non-nil `defalt` via `Fcopy_sequence`.
    let orig_defalt = copy
        .as_char_table_obj()
        .map(neovm_value::tagged::header::CharTableObj::defalt)
        .unwrap_or(Value::NIL);
    let copy_defalt = if !orig_defalt.is_nil() {
        let copied = neovm_value::sequence_copy::copy_sequence_with_symbols(orig_defalt, mode)?;
        super::chartable::builtin_set_char_table_range(vec![copy, Value::NIL, copied], None)?;
        copied
    } else {
        Value::NIL
    };

    // 3. Copy extra slot 0 (docstrings vector) via `Fcopy_sequence`.
    //    Extra slot 1 (set-hash) stays `eq` to the source's slot 1.
    if let Some(extra0) =
        neovm_value::chartab::char_table_extra_slot_value(&copy, CATEGORY_DOCSTRING_SLOT as usize)
    {
        let copied_extra0 = neovm_value::sequence_copy::copy_sequence_with_symbols(extra0, mode)?;
        neovm_value::chartab::set_char_table_extra_slot(
            &copy,
            CATEGORY_DOCSTRING_SLOT as usize,
            copied_extra0,
        );
    }

    // 4. GNU `map_char_table (copy_category_entry, Qnil, table, table)`:
    //    copy each coalesced `EQ` run once via `Fcopy_sequence` so adjacent
    //    characters in the same run remain `eq` to each other and disjoint
    //    from the source table.
    let parent = copy
        .as_char_table_obj()
        .map(neovm_value::tagged::header::CharTableObj::parent)
        .unwrap_or(Value::NIL);

    if !neovm_value::chartab::is_char_table(&parent) {
        // Parent-free fast path: walk the freshly cloned char-table tree in
        // character order, coalescing adjacent `EQ` leaf values (with `nil`
        // resolved to `copy_defalt`) and writing each slot in place without
        // intermediate Vec/cons allocations or root-to-leaf descents.
        let mut prev_run: Option<(Value, Value)> = None;
        let top_len = copy
            .as_char_table_obj()
            .map(neovm_value::tagged::header::CharTableObj::contents_len)
            .unwrap_or(0);
        for idx in 0..top_len {
            let slot = copy
                .as_char_table_obj()
                .and_then(|ct| ct.content(idx))
                .unwrap_or(Value::NIL);
            if slot.as_sub_char_table_obj().is_some() {
                copy_category_sub_char_table_in_place(slot, copy_defalt, mode, &mut prev_run)?;
            } else {
                let effective = if slot.is_nil() { copy_defalt } else { slot };
                if effective.is_nil() {
                    prev_run = None;
                } else {
                    let copied = copy_category_run_value(effective, mode, &mut prev_run)?;
                    neovm_value::chartab::set_char_table_contents(copy, idx, copied);
                }
            }
        }
        neovm_value::chartab::set_char_table_ascii(copy, category_table_ascii_slot(copy));
    } else {
        // Parent-table path: consult `parent` for `nil` spans when `defalt` is
        // nil, matching GNU `map_char_table` (`src/chartab.c:735-896`).
        neovm_value::chartab::for_each_char_table_mapping_with_symbols(
            &copy,
            |key, val| {
                let copied = neovm_value::sequence_copy::copy_sequence_with_symbols(val, mode)?;
                if let Some(ch) = key.as_fixnum() {
                    neovm_value::chartab::char_table_set_char_direct(copy, ch, copied, mode);
                } else if key.is_cons() {
                    let from = key.cons_car().as_fixnum().unwrap_or(0);
                    let to = key.cons_cdr().as_fixnum().unwrap_or(from);
                    neovm_value::chartab::char_table_set_range_direct(copy, from, to, copied, mode);
                }
                Ok(())
            },
            mode,
        )?;
    }

    Ok(copy)
}

fn category_doc_index(category: char) -> usize {
    (category as usize) - (CATEGORY_MIN as usize)
}

fn category_docstrings(table: Value) -> Result<Value, Flow> {
    super::chartable::builtin_char_table_extra_slot(vec![
        table,
        Value::fixnum(CATEGORY_DOCSTRING_SLOT),
    ])
}

fn category_docstring_in_table(table: Value, category: char) -> Result<Value, Flow> {
    let docs = category_docstrings(table)?;
    if !docs.is_vector() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("vectorp"), docs],
        ));
    };
    let docs = docs.as_vector_data().unwrap().clone();
    Ok(docs
        .get(category_doc_index(category))
        .copied()
        .unwrap_or(Value::NIL))
}

fn set_category_docstring_in_table(
    table: Value,
    category: char,
    docstring: Value,
) -> Result<(), Flow> {
    let docs = category_docstrings(table)?;
    if !docs.is_vector() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("vectorp"), docs],
        ));
    };
    let idx = category_doc_index(category);
    if docs.as_vector_data().is_some_and(|vec| idx < vec.len()) {
        let _ = docs.set_vector_slot(idx, docstring);
    }
    Ok(())
}

fn current_buffer_category_table_in_buffers(
    mut buffers: neovm_edit::buffer::BufferManagerMut<'_>,
) -> Result<Value, Flow> {
    use neovm_edit::buffer::buffer::BUFFER_SLOT_CATEGORY_TABLE;
    let current_id = buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let table = buffers
        .get(current_id)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?
        .slots()[BUFFER_SLOT_CATEGORY_TABLE.index()];

    // Mirrors GNU `Fcategory_table` (`category.c:184-189`):
    //     return BVAR (current_buffer, category_table);
    if !table.is_nil() {
        return Ok(table);
    }

    // Slot unset: seed from the standard category table —
    // matches GNU `reset_buffer` cloning the standard table into
    // a fresh buffer.
    let fallback = ensure_standard_category_table_object()?;
    let _ = buffers.set_buffer_slot(current_id, BUFFER_SLOT_CATEGORY_TABLE, fallback);
    Ok(fallback)
}

fn check_category_table_in_buffers_with_symbols(
    buffers: neovm_edit::buffer::BufferManagerMut<'_>,
    table: Option<Value>,
    mode: SymbolMode,
) -> Result<Value, Flow> {
    match table {
        None => current_buffer_category_table_in_buffers(buffers),
        Some(t) if t.is_nil() => current_buffer_category_table_in_buffers(buffers),
        Some(table) => {
            if !is_category_table_value_with_symbols(&table, mode)? {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("category-table-p"), table],
                ));
            }
            Ok(table)
        }
    }
}

fn check_category_table<H: TextHost>(host: &mut H, table: Option<Value>) -> Result<Value, Flow> {
    let mode = host.symbol_mode();
    check_category_table_in_buffers_with_symbols(host.buffers_view_mut(), table, mode)
}

fn set_current_buffer_category_table_in_buffers(
    mut buffers: neovm_edit::buffer::BufferManagerMut<'_>,
    table: Value,
) -> Result<(), Flow> {
    use neovm_edit::buffer::buffer::BUFFER_SLOT_CATEGORY_TABLE;
    let current_id = buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    // Mirrors GNU `Fset_category_table` (`category.c:262-275`):
    //     bset_category_table (current_buffer, table);
    //     SET_PER_BUFFER_VALUE_P (current_buffer,
    //                             PER_BUFFER_VAR_IDX (category_table), 1);
    buffers
        .set_buffer_slot_local(current_id, BUFFER_SLOT_CATEGORY_TABLE, table)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    Ok(())
}

fn category_set_contains(category_set: &Value, category: char) -> Result<bool, Flow> {
    let Some(view) = BoolVectorView::of(category_set) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("categorysetp"), *category_set],
        ));
    };
    let index = category as usize;
    Ok(index < view.len() && view.get(index))
}

#[doc(hidden)]
pub fn active_category_table_for_buffer(
    buffer: Option<&neovm_edit::buffer::Buffer>,
) -> Result<Value, Flow> {
    if let Some(buffer) = buffer {
        let table = buffer.slots()[neovm_edit::buffer::buffer::BUFFER_SLOT_CATEGORY_TABLE.index()];
        if !table.is_nil() {
            return Ok(table);
        }
    }
    ensure_standard_category_table_object()
}

fn set_category_set_member(
    category_set: &Value,
    category: char,
    present: bool,
) -> Result<(), Flow> {
    if !boolvec::is_bool_vector(category_set) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("categorysetp"), *category_set],
        ));
    };
    let _ = boolvec::bool_vector_set(category_set, category as usize, present);
    Ok(())
}

#[cfg(test)]
pub(crate) fn builtin_category_table_p(args: Vec<Value>) -> EvalResult {
    builtin_category_table_p_with_symbols_slice(&args, SymbolMode::Bare)
}

pub(crate) fn builtin_category_table_p_with_symbols_slice(
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("category-table-p", &args, 1)?;
    Ok(Value::bool_val(is_category_table_value_with_symbols(
        &args[0], mode,
    )?))
}

#[doc(hidden)]
#[inline]
pub fn builtin_make_category_table(args: Vec<Value>) -> EvalResult {
    builtin_make_category_table_slice(&args)
}

#[doc(hidden)]
pub fn builtin_make_category_table_slice(args: &[Value]) -> EvalResult {
    expect_max_args("make-category-table", &args, 0)?;
    make_category_table_object()
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_copy_category_table(args: Vec<Value>) -> EvalResult {
    builtin_copy_category_table_with_symbols_slice(&args, SymbolMode::Bare)
}

pub(crate) fn builtin_copy_category_table_with_symbols_slice(
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_max_args("copy-category-table", &args, 1)?;

    let source = match args.first() {
        None => ensure_standard_category_table_object()?,
        Some(t) if t.is_nil() => ensure_standard_category_table_object()?,
        Some(table) => {
            if !is_category_table_value_with_symbols(table, mode)? {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("category-table-p"), *table],
                ));
            }
            *table
        }
    };

    deep_copy_category_table_with_symbols(&source, mode)
}

#[doc(hidden)]
#[inline]
pub fn builtin_make_category_set(args: Vec<Value>) -> EvalResult {
    builtin_make_category_set_slice(&args)
}

#[doc(hidden)]
pub fn builtin_make_category_set_slice(args: &[Value]) -> EvalResult {
    expect_args("make-category-set", &args, 1)?;

    let Some(string) = args[0].as_lisp_string() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    };

    // GNU's `Fmake_category_set` rejects multibyte strings outright, then walks
    // the raw bytes of the unibyte string, validating each with `CHECK_CATEGORY`.
    if string.is_multibyte() {
        return Err(signal(
            "error",
            vec![Value::string("Multibyte string in ‘make-category-set’")],
        ));
    }

    let mut bits = 0u128;
    for &byte in string.as_bytes() {
        let category = check_category(&Value::fixnum(i64::from(byte)))?;
        bits |= 1u128 << category;
    }
    Ok(make_category_set_from_bits(bits))
}

#[doc(hidden)]
#[inline]
pub fn builtin_category_set_mnemonics(args: Vec<Value>) -> EvalResult {
    builtin_category_set_mnemonics_slice(&args)
}

#[doc(hidden)]
pub fn builtin_category_set_mnemonics_slice(args: &[Value]) -> EvalResult {
    expect_args("category-set-mnemonics", &args, 1)?;

    // GNU `CHECK_CATEGORY_SET`: a bool-vector of exactly 128 bits.
    let Some(bits) = category_set_bits(&args[0]) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("categorysetp"), args[0]],
        ));
    };

    let mut out = String::new();
    for idx in CATEGORY_MIN as usize..=CATEGORY_MAX as usize {
        if bits & (1u128 << idx) != 0 {
            out.push(idx as u8 as char);
        }
    }

    Ok(Value::string(&out))
}

#[doc(hidden)]
#[inline]
pub fn builtin_modify_category_entry<H: TextHost>(host: &mut H, args: Vec<Value>) -> EvalResult {
    builtin_modify_category_entry_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_modify_category_entry_slice<H: TextHost>(
    host: &mut H,
    args: &[Value],
) -> EvalResult {
    expect_min_args("modify-category-entry", &args, 2)?;
    expect_max_args("modify-category-entry", &args, 4)?;

    let category = extract_char(&args[1], "modify-category-entry")?;
    if !is_category_letter(category) {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Invalid category character '{}': must be 0x20..0x7E",
                category
            ))],
        ));
    }

    let table = check_category_table(host, args.get(2).copied())?;
    if category_docstring_in_table(table, category)?.is_nil() {
        return Err(signal(
            "error",
            vec![Value::string(format!("Undefined category: {}", category))],
        ));
    }
    let reset = args.get(3).is_some_and(|v| v.is_truthy());

    let (start, end) = match args[0].kind() {
        ValueKind::Cons => {
            let car = args[0].cons_car();
            let cdr = args[0].cons_cdr();
            (
                extract_char_code(&car, "modify-category-entry")?,
                extract_char_code(&cdr, "modify-category-entry")?,
            )
        }
        _ => {
            let ch = extract_char_code(&args[0], "modify-category-entry")?;
            (ch, ch)
        }
    };

    if start > end {
        return Ok(Value::NIL);
    }

    if start == end && (0..=neovm_value::emacs_char::MAX_CHAR as i64).contains(&start) {
        let existing = super::chartable::ct_lookup(&table, start)?;
        let has_category = category_set_contains(&existing, category)?;
        if has_category == reset {
            let updated = category_set_with_member(table, existing, category, !reset)?;
            super::chartable::builtin_set_char_table_range(
                vec![table, Value::fixnum(start), updated],
                None,
            )?;
        }
        return Ok(Value::NIL);
    }

    for (existing, cursor, to) in
        super::chartable::char_table_atomic_runs_in_range(&table, start, end)?
    {
        let has_category = category_set_contains(&existing, category)?;
        if has_category == reset {
            let updated = category_set_with_member(table, existing, category, !reset)?;
            let chunk_end = to.min(end);
            let key = if cursor == chunk_end {
                Value::fixnum(cursor)
            } else {
                Value::cons(Value::fixnum(cursor), Value::fixnum(chunk_end))
            };
            super::chartable::builtin_set_char_table_range(vec![table, key, updated], None)?;
        }
    }

    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_define_category<H: TextHost>(host: &mut H, args: Vec<Value>) -> EvalResult {
    builtin_define_category_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_define_category_slice<H: TextHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_min_args("define-category", &args, 2)?;
    expect_max_args("define-category", &args, 3)?;

    let category_code = check_category(&args[0])?;
    let category = char::from_u32(category_code as u32).expect("category in ASCII graphic range");
    let docstring = match args[1].kind() {
        ValueKind::String => args[1],
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), args[1]],
            ));
        }
    };
    let table = check_category_table(host, args.get(2).copied())?;
    if !category_docstring_in_table(table, category)?.is_nil() {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Category ‘{}’ is already defined",
                category
            ))],
        ));
    }

    set_category_docstring_in_table(table, category, docstring)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_category_docstring<H: TextHost>(host: &mut H, args: Vec<Value>) -> EvalResult {
    builtin_category_docstring_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_category_docstring_slice<H: TextHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_min_args("category-docstring", &args, 1)?;
    expect_max_args("category-docstring", &args, 2)?;

    let category = extract_char(&args[0], "category-docstring")?;
    let table = check_category_table(host, args.get(1).copied())?;
    category_docstring_in_table(table, category)
}

#[doc(hidden)]
#[inline]
pub fn builtin_get_unused_category<H: TextHost>(host: &mut H, args: Vec<Value>) -> EvalResult {
    builtin_get_unused_category_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_get_unused_category_slice<H: TextHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_max_args("get-unused-category", &args, 1)?;

    let table = check_category_table(host, args.first().copied())?;
    for code in CATEGORY_MIN..=CATEGORY_MAX {
        let category = char::from_u32(code as u32).expect("ASCII category code");
        if category_docstring_in_table(table, category)?.is_nil() {
            return Ok(Value::char(category));
        }
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
#[inline]
pub fn builtin_char_category_set<H: TextHost>(host: &mut H, args: Vec<Value>) -> EvalResult {
    builtin_char_category_set_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_char_category_set_slice<H: TextHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_args("char-category-set", &args, 1)?;
    let _ = extract_char_code(&args[0], "char-category-set")?;
    let table = current_buffer_category_table_in_buffers(host.buffers_view_mut())?;
    super::chartable::builtin_char_table_range_with_style(
        vec![table, args[0]],
        None,
        host.symbol_mode(),
    )
}

#[doc(hidden)]
#[inline]
pub fn builtin_category_table<H: TextHost>(host: &mut H, args: Vec<Value>) -> EvalResult {
    builtin_category_table_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_category_table_slice<H: TextHost>(host: &mut H, args: &[Value]) -> EvalResult {
    builtin_category_table_in_buffers_slice(host.buffers_view_mut(), args)
}

pub(crate) fn builtin_category_table_in_buffers_slice(
    buffers: neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
) -> EvalResult {
    expect_max_args("category-table", &args, 0)?;
    current_buffer_category_table_in_buffers(buffers)
}

#[doc(hidden)]
#[inline]
pub fn builtin_standard_category_table<H: TextHost>(_host: &mut H, args: Vec<Value>) -> EvalResult {
    builtin_standard_category_table_slice(_host, &args)
}

#[doc(hidden)]
pub fn builtin_standard_category_table_slice<H: TextHost>(
    _host: &mut H,
    args: &[Value],
) -> EvalResult {
    expect_max_args("standard-category-table", &args, 0)?;
    ensure_standard_category_table_object()
}

#[doc(hidden)]
#[inline]
pub fn builtin_set_category_table<H: TextHost>(host: &mut H, args: Vec<Value>) -> EvalResult {
    builtin_set_category_table_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_set_category_table_slice<H: TextHost>(host: &mut H, args: &[Value]) -> EvalResult {
    let mode = host.symbol_mode();
    builtin_set_category_table_in_buffers_with_symbols_slice(host.buffers_view_mut(), args, mode)
}

pub(crate) fn builtin_set_category_table_in_buffers_with_symbols_slice(
    mut buffers: neovm_edit::buffer::BufferManagerMut<'_>,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_args("set-category-table", &args, 1)?;

    let installed = check_category_table_in_buffers_with_symbols(
        buffers.reborrow(),
        args.first().copied(),
        mode,
    )?;
    set_current_buffer_category_table_in_buffers(buffers, installed)?;
    Ok(installed)
}

#[doc(hidden)]
#[inline]
pub fn builtin_category_table_p_in_state<H: TextHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    builtin_category_table_p_in_state_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_category_table_p_in_state_slice<H: TextHost>(
    host: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_category_table_p_with_symbols_slice(args, host.symbol_mode())
}

#[doc(hidden)]
#[inline]
pub fn builtin_copy_category_table_in_state<H: TextHost>(
    host: &mut H,
    args: Vec<Value>,
) -> EvalResult {
    builtin_copy_category_table_in_state_slice(host, &args)
}

#[doc(hidden)]
pub fn builtin_copy_category_table_in_state_slice<H: TextHost>(
    host: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_copy_category_table_with_symbols_slice(args, host.symbol_mode())
}

pub(crate) fn char_has_category_in_table_with_symbols(
    table: Value,
    c: char,
    category: u8,
    mode: SymbolMode,
) -> Result<bool, Flow> {
    let category_set = super::chartable::ct_lookup_with_symbols(&table, c as i64, mode)?;
    category_set_contains(&category_set, category as char)
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        h,
        STANDARD_CATEGORY_TABLE_HEAP.with(|slot| slot.get() as u64),
    );
    neovm_value::tls_fingerprint::mix(
        h,
        STANDARD_CATEGORY_TABLE_OBJECT.with(|slot| slot.borrow().is_some() as u64),
    );
}

#[cfg(test)]
#[path = "tests/category_test.rs"]
mod tests;
