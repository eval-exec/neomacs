//! Composition builtins (complex script rendering).
//!
//! GNU Emacs records explicit compositions as a `composition` text property.
//! The display engine later validates and registers those properties when it
//! needs glyph data.  The Lisp-visible mutation semantics live here.

use super::chartable::make_char_table_value;
use crate::emacs_core::text_host::TextHost;
use neomacs_display_protocol::glyph_matrix::{TerminalComposition, TerminalCompositionCell};
use neovm_edit::buffer::{CharLen, CharPos0, CharRange, EmacsByteRange};
use neovm_value::emacs_char::EmacsChar;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_args_range, expect_max_args};
use neovm_value::value::ValueKind;
use neovm_value::value::scratch_bridge::{
    push_scratch_gc_root, restore_scratch_gc_roots, save_scratch_gc_roots,
};
use neovm_value::value::*;
use unicode_general_category::GeneralCategory;

pub use neovm_edit::buffer::composition::{
    AutomaticCompositionSpan, BYTES_SCANNED, MAX_AUTO_COMPOSITION_LOOKBACK, fast_path,
};

/// Install the substrate's static composition seams (stage-3 C7).  Idempotent;
/// called at evaluator construction and by the text-side entry points so tests
/// that scan buffers without a live evaluator still get the queries.
#[doc(hidden)]
pub fn install_substrate_seams() {
    // Fast path: these entry points run once per window scan, so avoid a
    // `OnceLock::set` RMW per call.  The lock contents are still read through
    // `OnceLock::get`, which synchronizes with the setter on its own.
    static INSTALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if INSTALLED.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    neovm_edit::buffer::composition::install(
        neovm_edit::buffer::composition::CompositionSeams::new(
            automatic_composition_spans_in_with_symbols,
            ascii_has_no_composition_rules_with_symbols,
            composition_prop_symbol,
            composition_width_for_property,
        ),
    );
    INSTALLED.store(true, std::sync::atomic::Ordering::Release);
}

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

fn expect_integer_or_marker_p(arg: &Value) -> Result<(), Flow> {
    match arg.kind() {
        ValueKind::Fixnum(_) => Ok(()),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), *arg],
        )),
    }
}

fn integer_value(arg: &Value) -> i64 {
    match arg.kind() {
        ValueKind::Fixnum(n) => n,
        _ => 0,
    }
}

fn expect_composition_components(arg: Value) -> Result<(), Flow> {
    if arg.is_nil() || arg.is_fixnum() || arg.is_cons() || arg.is_string() || arg.is_vector() {
        Ok(())
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("vectorp"), arg],
        ))
    }
}

pub(crate) fn composition_property(
    start: i64,
    end: i64,
    components: Value,
    modification_func: Value,
) -> Value {
    Value::cons(
        Value::cons(Value::fixnum(end - start), components),
        modification_func,
    )
}

fn expect_string_value(arg: &Value) -> Result<&neovm_value::heap_types::LispString, Flow> {
    arg.as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *arg],
        )
    })
}

fn validate_subarray_indices(
    array: Value,
    from: Value,
    to: Value,
    size: i64,
) -> Result<(i64, i64), Flow> {
    fn normalize_index(value: Value, default: i64, size: i64) -> Result<i64, Flow> {
        if value.is_nil() {
            return Ok(default);
        }
        let raw = match value.kind() {
            ValueKind::Fixnum(n) => n,
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("integerp"), value],
                ));
            }
        };
        Ok(if raw < 0 { raw + size } else { raw })
    }

    let from_idx = normalize_index(from, 0, size)?;
    let to_idx = normalize_index(to, size, size)?;
    if !(0 <= from_idx && from_idx <= to_idx && to_idx <= size) {
        return Err(signal(LispCondition::ArgsOutOfRange, vec![array, from, to]));
    }
    Ok((from_idx, to_idx))
}

// ---------------------------------------------------------------------------
// Pure builtins
// ---------------------------------------------------------------------------

/// Context-backed `(compose-region-internal START END &optional COMPONENTS MODIFICATION-FUNC)`.
#[doc(hidden)]
pub fn compose_region_internal<H: TextHost>(ctx: &mut H, args: &[Value]) -> EvalResult {
    expect_args_range("compose-region-internal", &args, 2, 4)?;
    // GNU `Fcompose_region_internal` runs `validate_region (&start, &end)`
    // (buffer.c), which resolves markers, swaps so the lower bound comes first,
    // then bounds-checks against `BEGV`/`ZV`.
    let mut beg = neovm_edit::emacs_core::buffer::expect_integer_or_marker_in_buffers(
        ctx.buffers(),
        &args[0],
    )?;
    let mut end = neovm_edit::emacs_core::buffer::expect_integer_or_marker_in_buffers(
        ctx.buffers(),
        &args[1],
    )?;
    if end < beg {
        std::mem::swap(&mut beg, &mut end);
    }
    let components = args.get(2).copied().unwrap_or(Value::NIL);
    let modification_func = args.get(3).copied().unwrap_or(Value::NIL);
    expect_composition_components(components)?;

    let (buffer_handle, point_min, point_max) = if let Some(buf) = ctx.buffers().current_buffer() {
        (
            Value::make_buffer(buf.id()),
            buf.point_min_lisp_char_pos().as_i64(),
            buf.point_max_lisp_char_pos().as_i64(),
        )
    } else {
        (Value::NIL, 1, 1)
    };
    if beg < point_min || end > point_max {
        // GNU `args_out_of_range_3` reports the original (un-swapped) arguments.
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![buffer_handle, args[0], args[1]],
        ));
    }

    let prop = composition_property(beg, end, components, modification_func);
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        ctx,
        Value::fixnum(beg),
        Value::fixnum(end),
        Value::symbol("composition"),
        prop,
        Value::NIL,
    )?;

    Ok(Value::NIL)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// `(compose-string-internal STRING START END &optional COMPONENTS MODIFICATION-FUNC)`
///
/// Compose text in STRING between indices START and END.
pub(crate) fn compose_string_internal(args: &[Value]) -> EvalResult {
    expect_args_range("compose-string-internal", &args, 3, 5)?;
    if !args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    }
    let components = args.get(3).copied().unwrap_or(Value::NIL);
    let modification_func = args.get(4).copied().unwrap_or(Value::NIL);

    let len = expect_string_value(&args[0])?.schars() as i64;
    let (start, end) = validate_subarray_indices(args[0], args[1], args[2], len)?;
    let char_start = usize::try_from(start).expect("validated non-negative string start");
    let char_end = usize::try_from(end).expect("validated non-negative string end");
    let char_len = usize::try_from(len).expect("string character length fits usize");
    let prop = composition_property(start, end, components, modification_func);
    let mut table = get_string_text_properties_table_for_value(args[0]).unwrap_or_default();
    table.put_property_for_object_char_len(
        CharRange::new(CharPos0::new(char_start), CharPos0::new(char_end)),
        CharLen::new(char_len),
        Value::symbol("composition"),
        prop,
    );
    neovm_edit::emacs_core::textprop::save_string_props_for_value(args[0], table);

    Ok(args[0])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegisteredComposition {
    relative_p: bool,
    width: i64,
}

thread_local! {
    /// Mirrors GNU's `composition_hash_table` (dedup: component chars -> id) plus
    /// the `(relative_p, width)` fields of `composition_table[id]`. The id
    /// counter is GNU's `n_compositions`. Keyed on the component char codes so
    /// there is no GC interaction; `entries[id]` lets a later
    /// `find-composition`/`string-width` of a registered (Form-B) property
    /// recover the cached `relative-p` and `width` recorded at registration.
    static COMPOSITION_REGISTRY: std::cell::RefCell<CompositionRegistry> =
        std::cell::RefCell::new(CompositionRegistry {
            next_id: 0,
            dedup: std::collections::HashMap::new(),
            entries: Vec::new(),
        });
}

struct CompositionRegistry {
    next_id: i64,
    dedup: std::collections::HashMap<Vec<i64>, i64>,
    entries: Vec<RegisteredComposition>,
}

/// The component char codes of a key vector, or None if any element is not a
/// fixnum (rule-based components carrying cons rules — not deduped, like a
/// distinct GNU registration).
fn composition_key_codes(key: &Value) -> Option<Vec<i64>> {
    let items = key.as_vector_data()?;
    let mut codes = Vec::with_capacity(items.len());
    for item in items.iter() {
        codes.push(item.as_fixnum()?);
    }
    Some(codes)
}

/// GNU `get_composition_id` id assignment: reuse the id (and its cached
/// `(relative_p, width)`) of an identical composition (same component chars)
/// else allocate the next id, recording its `(relative_p, width)` in
/// `composition_table`.
fn composition_assign_id(
    key: &Value,
    relative_p: bool,
    width: i64,
) -> (i64, RegisteredComposition) {
    let codes = composition_key_codes(key);
    COMPOSITION_REGISTRY.with(|reg| {
        let mut reg = reg.borrow_mut();
        if let Some(codes) = &codes
            && let Some(&id) = reg.dedup.get(codes)
        {
            let entry = reg
                .entries
                .get(id as usize)
                .copied()
                .unwrap_or(RegisteredComposition { relative_p, width });
            return (id, entry);
        }
        let id = reg.next_id;
        reg.next_id += 1;
        if let Some(codes) = codes {
            reg.dedup.insert(codes, id);
        }
        let entry = RegisteredComposition { relative_p, width };
        reg.entries.push(entry);
        (id, entry)
    })
}

fn composition_lookup_entry(id: i64) -> Option<RegisteredComposition> {
    COMPOSITION_REGISTRY.with(|reg| reg.borrow().entries.get(id as usize).copied())
}

fn composition_lookup_relative(id: i64) -> bool {
    composition_lookup_entry(id).map_or(true, |entry| entry.relative_p)
}

/// Decode either composition form into `(length, components-or-vec, mod-func,
/// registered-id)`. `registered-id` is `Some` for Form-B (then the second value
/// is the components vector), `None` for Form-A (the raw components).
fn composition_parts_any(prop: Value) -> Option<(i64, Value, Value, Option<i64>)> {
    if !prop.is_cons() {
        return None;
    }
    let head = prop.cons_car();
    if let Some(id) = head.as_fixnum() {
        // Form-B: (ID . (LENGTH COMPONENTS-VEC . MOD)).
        let rest = prop.cons_cdr();
        if !rest.is_cons() {
            return None;
        }
        let length = rest.cons_car().as_fixnum()?;
        let after = rest.cons_cdr();
        if !after.is_cons() {
            return None;
        }
        Some((length, after.cons_car(), after.cons_cdr(), Some(id)))
    } else if head.is_cons() {
        // Form-A: ((LENGTH . COMPONENTS) . MOD).
        let length = head.cons_car().as_fixnum()?;
        Some((length, head.cons_cdr(), prop.cons_cdr(), None))
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompositionDisplayText {
    text: String,
    char_len: usize,
}

impl CompositionDisplayText {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn char_len(&self) -> usize {
        self.char_len
    }
}

fn composition_char_from_code(code: i64) -> Option<char> {
    u32::try_from(code).ok().and_then(char::from_u32)
}

/// A component in GNU's static composition vector.
///
/// TAB is structural: it requests left/right padding around an adjacent
/// glyph, but is never itself emitted (`term.c:615`, `xdisp.c:30837`).  Keeping
/// it distinct from a drawable character prevents a later display consumer
/// from accidentally expanding it as an ordinary terminal tab.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CompositionDisplayComponent {
    Glyph(char),
    PaddingMarker,
}

impl CompositionDisplayComponent {
    fn from_code(code: i64) -> Option<Self> {
        let ch = composition_char_from_code(code)?;
        Some(if ch == '\t' {
            Self::PaddingMarker
        } else {
            Self::Glyph(ch)
        })
    }

    fn append_visible_text(self, text: &mut String) {
        if let Self::Glyph(ch) = self {
            text.push(ch);
        }
    }
}

fn composition_chars_display_text(chars: impl IntoIterator<Item = char>) -> String {
    let mut text = String::new();
    for ch in chars {
        let component = if ch == '\t' {
            CompositionDisplayComponent::PaddingMarker
        } else {
            CompositionDisplayComponent::Glyph(ch)
        };
        component.append_visible_text(&mut text);
    }
    text
}

fn composition_components_display_text(components: Value, relative_p: bool) -> Option<String> {
    match components.kind() {
        ValueKind::Fixnum(code) => CompositionDisplayComponent::from_code(code).map(|component| {
            let mut text = String::new();
            component.append_visible_text(&mut text);
            text
        }),
        ValueKind::String => components
            .as_runtime_string_owned()
            .map(|components| composition_chars_display_text(components.chars())),
        ValueKind::Cons => {
            let items = list_to_vec(&components)?;
            composition_items_display_text(items.into_iter(), relative_p)
        }
        _ if components.is_vector() => {
            let items = components.as_vector_data()?;
            composition_items_display_text(items.iter(), relative_p)
        }
        _ => None,
    }
}

fn composition_items_display_text(
    items: impl ExactSizeIterator<Item = Value>,
    relative_p: bool,
) -> Option<String> {
    if items.len() == 0 {
        return Some(String::new());
    }
    if !relative_p && items.len().is_multiple_of(2) {
        return None;
    }
    let mut text = String::new();
    let step = if relative_p { 1 } else { 2 };
    for item in items.step_by(step) {
        let code = item.as_fixnum()?;
        CompositionDisplayComponent::from_code(code)?.append_visible_text(&mut text);
    }
    Some(text)
}

/// Decode the text a static `composition` property should display.
///
/// GNU redisplay drives this through `composition_it`/gstrings.  The Rust
/// display source uses this narrower value-level helper to avoid falling back
/// to the underlying raw buffer character for explicit replacement
/// compositions such as org-superstar and prettify-symbols.
pub fn composition_display_text_for_property(prop: Value) -> Option<CompositionDisplayText> {
    let (length, components, _, registered) = composition_parts_any(prop)?;
    if length <= 0 {
        return None;
    }
    let relative_p = registered
        .map(composition_lookup_relative)
        .unwrap_or_else(|| composition_relative_p(components));
    Some(CompositionDisplayText {
        text: composition_components_display_text(components, relative_p)?,
        char_len: usize::try_from(length).ok()?,
    })
}

/// GNU `get_composition_id`: register a Form-A composition and rewrite the
/// (shared) property cons in place to Form-B `(ID LENGTH COMPONENTS-VEC . MOD)`.
/// Direct car/cdr mutation matches GNU's `XSETCAR`/`XSETCDR` — it upgrades the
/// stored property without re-running put-text-property or touching
/// buffer-modified-p. Returns the composition id.
fn composition_register_prop(
    prop: Value,
    key: Value,
    length: i64,
    mod_func: Value,
    relative_p: bool,
    width: i64,
) -> (i64, RegisteredComposition) {
    let (id, entry) = composition_assign_id(&key, relative_p, width);
    let saved = save_scratch_gc_roots();
    push_scratch_gc_root(key);
    push_scratch_gc_root(mod_func);
    let new_cdr = Value::cons(Value::fixnum(length), Value::cons(key, mod_func));
    prop.set_car(Value::fixnum(id));
    prop.set_cdr(new_cdr);
    restore_scratch_gc_roots(saved);
    (id, entry)
}

/// The `composition` property symbol, interned once.
///
/// GNU keeps this as the staticpro'd `Qcomposition`. `composition_width_for_property`
/// runs once per display stop of every column/screen-line scan (via
/// `indent::composition_run_at`), so `Value::symbol("composition")` re-hashed
/// the name on each probe -- one of the two ~2M-per-ELB-`scroll` intern
/// sources. Caches the `SymId` rather than the `Value`, matching
/// `cached_symbol_id!` in `runtime/eval` and the `syntax-table` symbol in
/// `text/syntax`: an id is a plain index, so it cannot be invalidated by GC
/// the way a cached pointer could. Threading: the id resolves once from the
/// process-global symbol registry via `OnceLock` and reads lock-free; no
/// Lisp state is cached.
#[inline(always)]
fn composition_prop_symbol() -> Value {
    static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    Value::symbol(*SYMBOL.get_or_init(|| neovm_value::intern::intern("composition")))
}

/// Display width and character length of the composition whose `composition`
/// text property begins at 1-based buffer position `charpos1`, or None if there
/// is no valid composition there. This is GNU's `get_composition_id` as called
/// from `current_column_1`: it returns the composed glyphs' width over the
/// covered characters AND, the first time the composition is seen, registers it
/// — rewriting the property from Form-A to Form-B in place.
pub(crate) fn composition_width_for_property(
    prop: Value,
    buffer: &neovm_edit::buffer::Buffer,
    charpos1: i64,
    width_env: neovm_edit::buffer::composition::CompositionWidthEnv,
) -> Option<neovm_edit::buffer::composition::CompositionMetrics> {
    install_substrate_seams();
    let (length, components, mod_func, registered) = composition_parts_any(prop)?;
    if length <= 0 {
        return None;
    }
    if let Some(id) = registered {
        // Already Form-B: return the cached `composition_table[id]->width`.
        let width = composition_lookup_entry(id).map_or_else(
            || {
                if composition_lookup_relative(id) {
                    composition_relative_width(&components, width_env)
                } else {
                    composition_rule_based_width(&components, width_env)
                }
            },
            |entry| entry.width,
        );
        return Some(neovm_edit::buffer::composition::CompositionMetrics {
            width,
            char_len: length,
        });
    }
    // Form-A: validate and compute width via `get_composition_id`, register
    // (rewrite in place to Form-B), and return the canonical registered width.
    let key =
        composition_components_key(Some(buffer), components, Value::NIL, charpos1, None, length);
    let initial_width = composition_get_id_width(components, &key, width_env)?;
    let relative_p = composition_relative_p(components);
    let (_, entry) =
        composition_register_prop(prop, key, length, mod_func, relative_p, initial_width);
    Some(neovm_edit::buffer::composition::CompositionMetrics {
        width: entry.width,
        char_len: length,
    })
}

/// Borrow `string`'s text-property table if it carries any non-nil
/// `composition` property in `[0, len)`, without cloning the table.
/// Plain strings and styled strings carrying only non-`composition` properties
/// (such as `face`) return `None` so `string-width` stays on its fast path.
pub fn string_composition_table(
    string: Value,
    len: usize,
) -> Option<&'static neovm_edit::buffer::text_props::TextPropertyTable> {
    let table = neovm_value::value::borrow_string_text_properties_table_for_value(string)?;
    let comp = composition_prop_symbol();
    table
        .has_any_non_nil_property_in_char_range(
            CharRange::new(CharPos0::new(0), CharPos0::new(len)),
            &[comp],
        )
        .then_some(table)
}

/// Display width and exclusive end char index of a valid stored `composition`
/// property starting at 0-based `char_pos` in `string`, reading directly from
/// a borrowed `TextPropertyTable` without copying. Mirrors GNU
/// `lisp_string_width` (`src/character.c:374-381`: `find_composition` +
/// `get_composition_id` -> `composition_table[cmp_id]->width`).
pub fn string_composition_width_at(
    string: Value,
    table: &neovm_edit::buffer::text_props::TextPropertyTable,
    buffers: &neovm_edit::buffer::BufferManager,
    width_env: neovm_edit::buffer::composition::CompositionWidthEnv,
    char_pos: usize,
    byte_pos: usize,
    len: usize,
) -> Option<(usize, usize)> {
    install_substrate_seams();
    if char_pos >= len {
        return None;
    }
    let comp = composition_prop_symbol();
    let (prop, start, end) = table.get_property_run_at_char_pos(CharPos0::new(char_pos), comp, len);
    let prop = prop.filter(|p| !p.is_nil())?;
    let start_i64 = start.get() as i64;
    let end_i64 = end.get() as i64;
    let (length, components, mod_func, registered) = composition_parts_any(prop)?;
    let registered_entry = registered.and_then(composition_lookup_entry);
    // GNU `get_composition_id` returns an already-registered Form-B ID without
    // re-validating stored length against the current substring run. Unregistered
    // Form-A (and forged/unknown Form-B IDs that miss the registry) still require
    // run-length validation.
    let check_start = if registered.is_some() {
        start_i64
    } else {
        char_pos as i64
    };
    if registered_entry.is_none() && !composition_valid_unregistered(check_start, end_i64, prop) {
        return None;
    }
    if length <= 0 {
        return None;
    }
    let width = if let Some(entry) = registered_entry {
        entry.width
    } else if let Some(id) = registered {
        if composition_lookup_relative(id) {
            composition_relative_width(&components, width_env)
        } else {
            composition_rule_based_width(&components, width_env)
        }
    } else {
        let key = composition_components_key(
            buffers.current_buffer(),
            components,
            string,
            char_pos as i64,
            Some(byte_pos),
            length,
        );
        let initial_width = composition_get_id_width(components, &key, width_env)?;
        let relative_p = composition_relative_p(components);
        let (_, entry) =
            composition_register_prop(prop, key, length, mod_func, relative_p, initial_width);
        entry.width
    };
    Some((width.max(0) as usize, end.get()))
}

/// GNU `composition_valid_p` restricted to the unregistered form: PROP is a
/// well-formed composition property whose stored length equals `end - start`.
fn composition_valid_unregistered(start: i64, end: i64, prop: Value) -> bool {
    let Some((length, components, _, registered)) = composition_parts_any(prop) else {
        return false;
    };
    if length != end - start {
        return false;
    }
    if registered.is_some() {
        // Form-B: components is the registered components vector.
        return true;
    }
    components.is_nil()
        || components.is_string()
        || components.is_vector()
        || components.is_fixnum()
        || components.is_cons()
}

/// GNU `composition_method`: relative unless the components describe explicit
/// composition rules. `find-composition` reports `relative-p` as nil only for
/// `COMPOSITION_WITH_RULE_ALTCHARS` (vector/list components); nil/char/string
/// components are relative.
fn composition_relative_p(components: Value) -> bool {
    components.is_nil() || components.is_fixnum() || components.is_string()
}

/// GNU `get_composition_id` key derivation: the components vector returned by
/// `find-composition`. A single char becomes `[char]`; a string or list is
/// `vconcat`-ed into a char vector; a vector is used as-is; nil takes the chars
/// of the composed range from the buffer (or STRING).
fn composition_components_key(
    buffer: Option<&neovm_edit::buffer::Buffer>,
    components: Value,
    string: Value,
    start: i64,
    byte_start: Option<usize>,
    nchars: i64,
) -> Value {
    match components.kind() {
        ValueKind::Fixnum(code) => Value::vector(vec![Value::fixnum(code)]),
        ValueKind::String => {
            let codes = neovm_value::strings_core::lisp_string_char_codes(
                components.as_lisp_string().expect("string"),
            );
            Value::vector(codes.into_iter().map(|c| Value::fixnum(c as i64)).collect())
        }
        ValueKind::Cons => Value::vector(list_to_vec(&components).unwrap_or_default()),
        _ if components.is_vector() => components,
        _ => {
            // nil components: decode only the composed `[start, start + nchars)` span,
            // preserving `lisp_string_char_codes`'s declared-character decoding (and
            // bounded zero-tail for declared multibyte strings whose `schars` exceeds
            // their byte payload).
            let codes: Vec<u32> = if let Some(text) = string.as_lisp_string() {
                let from = start.max(0) as usize;
                let to = ((start + nchars).max(0) as usize).min(text.schars());
                let count = to.saturating_sub(from);
                let mut out = Vec::with_capacity(count);
                let bytes = text.as_bytes();
                let mut bpos = byte_start.unwrap_or_else(|| text.char_to_byte_pos(from));
                if text.is_multibyte() {
                    for _ in 0..count {
                        let tail = bytes.get(bpos..).unwrap_or_default();
                        let (ch, len) =
                            neovm_value::heap_types::decode_declared_multibyte_char(tail);
                        out.push(ch.code());
                        bpos += len;
                    }
                } else {
                    let end = bpos.saturating_add(count).min(bytes.len());
                    out.extend(bytes[bpos..end].iter().map(|&b| u32::from(b)));
                }
                out
            } else if let Some(buf) = buffer {
                let byte_start = buf
                    .char_pos_to_emacs_byte_pos_clamped(CharPos0::new((start - 1).max(0) as usize));
                let byte_end = buf.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(
                    (start - 1 + nchars).max(0) as usize,
                ));
                let sub = buf
                    .buffer_substring_lisp_string_range(EmacsByteRange::new(byte_start, byte_end));
                neovm_value::strings_core::lisp_string_char_codes(&sub)
            } else {
                Vec::new()
            };
            Value::vector(codes.into_iter().map(|c| Value::fixnum(c as i64)).collect())
        }
    }
}

/// GNU `CHARACTER_WIDTH` (`src/buffer.h:1708-1716`) as called by
/// `get_composition_id`: TAB counts as 1 inside a composition, printable ASCII
/// (`0x20..0x7F`) is 1, newline (`0x0A`) is 0, non-ASCII consults the live
/// `char-width-table`, and other control characters honor `ctl-arrow`.
fn composition_char_width(
    code: i64,
    width_env: neovm_edit::buffer::composition::CompositionWidthEnv,
) -> i64 {
    if code == 9 || (0x20..0x7f).contains(&code) {
        1
    } else if code == 0x0a {
        0
    } else if (0x80..=0x3F_FFFF).contains(&code) {
        crate::encoding::char_width_in_table(width_env.char_width_table, code as u32) as i64
    } else if (0x00..0x20).contains(&code) || code == 0x7f {
        width_env.control_char_width.columns()
    } else {
        crate::encoding::char_width_for_code_with_display_table(code, None) as i64
    }
}

/// GNU relative/altchars width (`get_composition_id`, the
/// `method != COMPOSITION_WITH_RULE_ALTCHARS` branch): the maximum display
/// width over the component glyphs (TAB counts as 1), 0 for an empty
/// composition.
fn composition_relative_width(
    key: &Value,
    width_env: neovm_edit::buffer::composition::CompositionWidthEnv,
) -> i64 {
    let Some(items) = key.as_vector_data() else {
        return 0;
    };
    let mut width = 0i64;
    for item in items.iter() {
        if let ValueKind::Fixnum(code) = item.kind() {
            let this = composition_char_width(code, width_env);
            if width < this {
                width = this;
            }
        }
    }
    width
}

/// GNU rule-based width (`get_composition_id`, the
/// `COMPOSITION_WITH_RULE_ALTCHARS` branch, composite.c ~L344-390): walk the
/// `char rule char rule ...` key computing the leftmost/rightmost overlap
/// geometry from each rule's decoded reference points, then take the ceiling of
/// `rightmost - leftmost`. `glyph_len = (ASIZE(key)+1)/2` and the loop bound is
/// `i < glyph_len` over the key indices, exactly as GNU writes it.
fn composition_rule_based_width(
    key: &Value,
    width_env: neovm_edit::buffer::composition::CompositionWidthEnv,
) -> i64 {
    let Some(items) = key.as_vector_data() else {
        return 0;
    };
    let codes: Vec<i64> = items.iter().map(|v| v.as_fixnum().unwrap_or(0)).collect();
    if codes.is_empty() {
        return 0;
    }
    let glyph_len = codes.len().div_ceil(2);
    let mut leftmost = 0.0_f64;
    let ch0 = codes[0];
    let mut rightmost = if ch0 != b'\t' as i64 {
        composition_char_width(ch0, width_env) as f64
    } else {
        1.0
    };
    let mut i = 1usize;
    while i < glyph_len {
        let rule = codes[i];
        let ch = codes[i + 1];
        let this_width = if ch != b'\t' as i64 {
            composition_char_width(ch, width_env) as f64
        } else {
            1.0
        };
        // COMPOSITION_DECODE_REFS (composite.h): gref = (rule & 0xFF) / 12,
        // nref = (rule & 0xFF) % 12.
        let rule_code = rule & 0xFF;
        let mut gref = rule_code / 12;
        if gref > 12 {
            gref = 11;
        }
        let nref = rule_code % 12;
        let this_left = leftmost + (gref % 3) as f64 * (rightmost - leftmost) / 2.0
            - (nref % 3) as f64 * this_width / 2.0;
        if this_left < leftmost {
            leftmost = this_left;
        }
        if this_left + this_width > rightmost {
            rightmost = this_left + this_width;
        }
        i += 2;
    }
    // GNU truncates `rightmost - leftmost` to an int, then adds 1 if the
    // truncation lost a fractional part — i.e. the ceiling.
    (rightmost - leftmost).ceil() as i64
}

/// GNU `get_composition_id` validity + width. `components` is the raw Form-A
/// components used to derive the method; `key` is the derived component vector.
/// Returns the composition width, or `None` when `get_composition_id` would
/// return -1 (an invalid composition), in which case `Ffind_composition_internal`
/// reports only `(FROM TO)`.
fn composition_get_id_width(
    components: Value,
    key: &Value,
    width_env: neovm_edit::buffer::composition::CompositionWidthEnv,
) -> Option<i64> {
    let items = key.as_vector_data()?;
    let rule_based = !composition_relative_p(components);
    // GNU `get_composition_id` validates COMPONENTS that are vectors or lists.
    // A glyph-string (a vector whose first element is itself a vector) takes a
    // separate branch with no odd-length requirement; everything else
    // (rule/altchars vectors and lists) requires an odd-length, all-fixnum key.
    let is_glyph_string = components
        .as_vector_data()
        .is_some_and(|c| c.len() >= 2 && c.at(0).is_vector());
    if is_glyph_string {
        // Each composed glyph element must be a vector.
        if items.iter().skip(1).any(|v| !v.is_vector()) {
            return None;
        }
    } else if components.is_vector() || components.is_cons() {
        if items.len() % 2 == 0 {
            return None;
        }
        if items.iter().any(|v| !v.is_fixnum()) {
            return None;
        }
    }
    Some(if rule_based {
        composition_rule_based_width(key, width_env)
    } else {
        composition_relative_width(key, width_env)
    })
}

/// GNU `find_composition`/`get_property_and_range` for a buffer: the
/// `composition` property covering `from` (1-based), else the nearest one
/// toward `to` (-1 = none). Returns `(start, end, prop)` in 1-based positions.
fn find_composition_in_buffer(
    buf: &neovm_edit::buffer::buffer::Buffer,
    begv: i64,
    zv: i64,
    from: i64,
    to: i64,
    comp: Value,
) -> Option<(i64, i64, Value)> {
    let run_at = |charpos: i64| -> Option<(i64, i64, Value)> {
        if charpos < begv || charpos >= zv {
            return None;
        }
        let (prop, s, e) =
            buf.get_property_run_at_char_pos(CharPos0::new((charpos - 1) as usize), comp);
        match prop {
            Some(p) if !p.is_nil() => Some((s.get() as i64 + 1, e.get() as i64 + 1, p)),
            _ => None,
        }
    };
    if let Some(found) = run_at(from) {
        return Some(found);
    }
    if to < 0 || to == from {
        return None;
    }
    if to > from {
        // Forward: jump run by run until a composition appears before `to`.
        let mut pos = from;
        while pos < to {
            let (_p, _s, e) =
                buf.get_property_run_at_char_pos(CharPos0::new((pos - 1) as usize), comp);
            let next = e.get() as i64 + 1;
            if next <= pos || next >= to {
                return None;
            }
            if let Some(found) = run_at(next) {
                return Some(found);
            }
            pos = next;
        }
        None
    } else {
        // Backward: GNU checks the char before `from`, then scans backward.
        if let Some(found) = run_at(from - 1) {
            return Some(found);
        }
        let mut pos = from - 1;
        while pos > to {
            let (_p, s, _e) =
                buf.get_property_run_at_char_pos(CharPos0::new((pos - 1) as usize), comp);
            let prev = s.get() as i64; // 1-based position one before this run's start
            if prev <= to || prev >= pos {
                return None;
            }
            if let Some(found) = run_at(prev) {
                return Some(found);
            }
            pos = prev;
        }
        None
    }
}

/// How a caller bounds GNU's automatic-composition search.
///
/// Distinguish stored `composition' properties from display-driven automatic
/// compositions.  The former must pass Form-A/Form-B validation and may be
/// registered; the latter already carries the glyph string returned to Lisp.
enum LocatedComposition {
    Stored {
        start: i64,
        end: i64,
        property: Value,
    },
    Automatic {
        start: i64,
        end: i64,
        gstring: Value,
    },
}

/// Select the non-overlapping automatic-composition spans in `text` from the
/// live Lisp rule table.
///
/// This is the forward-search core of GNU `find_automatic_composition`
/// (`src/composite.c`).  Rules are attached to a trigger character, carry an
/// explicit lookback, and are tried in list order.  Once a rule matches, the
/// next search begins after the complete match so a later rule cannot form the
/// partially overlapping composition GNU rejects.
/// Take and reset [`BYTES_SCANNED`].
pub fn take_bytes_scanned() -> usize {
    BYTES_SCANNED.swap(0, std::sync::atomic::Ordering::Relaxed)
}

pub fn automatic_composition_spans(
    buffer: &neovm_edit::buffer::Buffer,
    composition_function_table: Value,
    text: &str,
) -> Vec<AutomaticCompositionSpan> {
    install_substrate_seams();
    automatic_composition_spans_in(buffer, composition_function_table, text, 0)
}

pub(crate) fn ascii_has_no_composition_rules_with_symbols(
    table: Value,
    mode: neovm_value::tagged::SymbolMode,
) -> bool {
    install_substrate_seams();
    if !super::chartable::is_char_table(&table) {
        return true;
    }
    (0..128).all(|ch| {
        super::chartable::ct_lookup_with_symbols(&table, ch, mode)
            .unwrap_or(Value::NIL)
            .is_nil()
    })
}

/// The rule table and buffer-owned regexp classification used by GNU's
/// `fast_looking_at`, even when the displayed object is a Lisp string.
///
/// Like other redisplay inputs these are references to live, rooted Lisp
/// tables, not a persistent cache. Keep this value within its evaluator's
/// redisplay transaction; it does not execute Lisp callbacks or own GC roots.
#[derive(Clone, Copy, Debug)]
pub struct AutomaticCompositionRules {
    table: Value,
    syntax: super::syntax::SyntaxTable,
    category: Option<Value>,
    symbol_mode: neovm_value::tagged::SymbolMode,
}

impl AutomaticCompositionRules {
    pub fn new(buffer: &neovm_edit::buffer::Buffer, table: Value) -> Option<Self> {
        Self::new_with_symbols(buffer, table, neovm_value::tagged::SymbolMode::Bare)
    }

    pub fn new_with_symbols(
        buffer: &neovm_edit::buffer::Buffer,
        table: Value,
        symbol_mode: neovm_value::tagged::SymbolMode,
    ) -> Option<Self> {
        super::chartable::is_char_table(&table).then(|| Self {
            table,
            symbol_mode,
            syntax: super::syntax::SyntaxTable::for_buffer(buffer),
            category: super::category::active_category_table_for_buffer(Some(buffer))
                .ok()
                .filter(|table| !table.is_nil()),
        })
    }

    /// Enumerate the original Lisp tables this view can read after a callback.
    /// The evaluator-side owner supplies the lifetime lease; enumeration does
    /// not consult the buffer again, execute Lisp, or traverse table contents.
    pub fn gc_roots(&self) -> impl Iterator<Item = Value> + '_ {
        [Some(self.table), Some(self.syntax.chartable), self.category]
            .into_iter()
            .flatten()
    }

    pub fn spans(self, text: &str) -> Vec<AutomaticCompositionSpan> {
        self.spans_in(text, 0)
    }

    fn spans_in(self, text: &str, char_offset: usize) -> Vec<AutomaticCompositionSpan> {
        let syntax = super::regex_emacs::BufferSyntaxLookup {
            syntax_table: self.syntax,
            category_table: self.category,
            word_boundary: super::regex_emacs::WordBoundaryLookup::default()
                .with_symbol_mode(self.symbol_mode),
            case_table: super::casetab::CaseTableOverride::standard_with_symbols(self.symbol_mode),
        };
        select_automatic_composition_spans(self.table, &syntax, text, char_offset)
    }
}

/// In-place UTF-8 character/byte cursor over a `&str`, mirroring GNU
/// `struct position_record` (`src/composite.c:1649`) without allocating a
/// `Vec<usize>` byte-offset table per call.
#[derive(Clone, Copy, Debug)]
struct StrCursor {
    char_pos: usize,
    byte_pos: usize,
}

impl StrCursor {
    fn from_char_pos(text: &str, target_char: usize) -> Option<Self> {
        let (byte_pos, stepped) = step_forward_utf8_chars(text.as_bytes(), 0, target_char);
        (stepped == target_char && byte_pos < text.len()).then_some(Self {
            char_pos: target_char,
            byte_pos,
        })
    }

    #[inline]
    fn char_at(self, text: &str) -> char {
        text[self.byte_pos..]
            .chars()
            .next()
            .expect("StrCursor byte_pos is inside text")
    }

    #[inline]
    fn step_back(&mut self, text: &str) -> bool {
        let Some(prev_byte) = step_back_utf8_chars(text.as_bytes(), self.byte_pos, 1) else {
            return false;
        };
        self.byte_pos = prev_byte;
        self.char_pos -= 1;
        true
    }

    #[inline]
    fn step_forward(&mut self, text: &str) -> bool {
        if self.byte_pos >= text.len() {
            return false;
        }
        let (next_byte, stepped) = step_forward_utf8_chars(text.as_bytes(), self.byte_pos, 1);
        if stepped == 0 {
            return false;
        }
        self.byte_pos = next_byte;
        self.char_pos += 1;
        true
    }
}

/// In-place character/byte cursor over a live `Buffer`, mirroring GNU
/// `struct position_record` (`src/composite.c:1649`) so `find-composition`
/// scans buffer bytes directly without copying the line or building an offset
/// table.
#[derive(Clone, Copy, Debug)]
struct BufferCursor {
    char_pos: i64,
    byte_pos: neovm_edit::buffer::EmacsBytePos,
}

impl BufferCursor {
    fn at_char_pos(buf: &neovm_edit::buffer::Buffer, char_pos: i64) -> Self {
        Self {
            char_pos,
            byte_pos: buf
                .lisp_pos_to_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(char_pos)),
        }
    }

    #[inline]
    fn char_code_at(self, buf: &neovm_edit::buffer::Buffer) -> Option<u32> {
        buf.char_after_emacs_byte_pos(self.byte_pos)
            .map(EmacsChar::code)
    }

    #[inline]
    fn step_back(
        &mut self,
        buf: &neovm_edit::buffer::Buffer,
        min_byte: neovm_edit::buffer::EmacsBytePos,
    ) -> bool {
        if self.byte_pos <= min_byte {
            return false;
        }
        let Some(len) = buf.char_before_emacs_byte_len(self.byte_pos) else {
            return false;
        };
        self.byte_pos = self.byte_pos.saturating_sub_len(len);
        self.char_pos -= 1;
        true
    }

    #[inline]
    fn step_forward(
        &mut self,
        buf: &neovm_edit::buffer::Buffer,
        max_byte: neovm_edit::buffer::EmacsBytePos,
    ) -> bool {
        if self.byte_pos >= max_byte {
            return false;
        }
        let Some(len) = buf.char_after_emacs_byte_len(self.byte_pos) else {
            return false;
        };
        self.byte_pos = self.byte_pos.add_len(len);
        self.char_pos += 1;
        true
    }
}

impl AutomaticCompositionRules {
    /// GNU `find_automatic_composition` over a text slice.
    ///
    /// `pos` and `limit` are character indices into `text`; `None` for the
    /// limit is GNU's negative LIMIT ("at POS").  `head` is the safe rewind
    /// bound (the first character after the previous newline, or 0 for a
    /// string).  `shape` builds and shapes one candidate composition;
    /// returning `None` is GNU's `autocmp_chars` nil.  The returned span is in
    /// slice character coordinates.
    ///
    /// The rewind/scan loop and its "last examined rule" result follow
    /// src/composite.c:1641-1875: a composable POS is rewound to the start of
    /// its composable run, rules are gated by `check_pos >= head` and by the
    /// LIMIT side, and a scan that finds no covering composition returns the
    /// result of the last rule it examined (nil when that rule failed).
    pub(crate) fn find_automatic_composition(
        self,
        text: &str,
        pos: usize,
        limit: Option<i64>,
        head: usize,
        shape: &mut dyn FnMut(usize, usize, Value) -> Option<Value>,
    ) -> Option<(usize, usize, Value)> {
        if text.is_empty() || head > pos {
            return None;
        }
        let Some(pos_cursor) = StrCursor::from_char_pos(text, pos) else {
            return None;
        };
        let char_count = if text.is_ascii() {
            text.len()
        } else {
            pos + text[pos_cursor.byte_pos..].chars().count()
        };
        let syntax = super::regex_emacs::BufferSyntaxLookup {
            syntax_table: self.syntax,
            category_table: self.category,
            word_boundary: super::regex_emacs::WordBoundaryLookup::default()
                .with_symbol_mode(self.symbol_mode),
            case_table: super::casetab::CaseTableOverride::standard_with_symbols(self.symbol_mode),
        };

        let limit = match limit {
            Some(limit) => limit.min(char_count as i64),
            None => pos as i64,
        };
        let tail = char_count;
        let mut fore_check_limit = if limit <= pos as i64 {
            (pos + 1 + MAX_AUTO_COMPOSITION_LOOKBACK).min(tail)
        } else {
            ((limit.max(0) as usize) + MAX_AUTO_COMPOSITION_LOOKBACK).min(tail)
        };
        let mut cur = pos_cursor;
        loop {
            let mut skip_rewind = false;
            if !char_composable_p(cur.char_at(text)) {
                if limit <= pos as i64 {
                    // Case (1): back up to the previous composable character.
                    loop {
                        if cur.char_pos as i64 <= limit || !cur.step_back(text) {
                            return None;
                        }
                        if char_composable_p(cur.char_at(text)) {
                            break;
                        }
                    }
                    fore_check_limit = (cur.char_pos + 1).min(tail);
                } else {
                    // Case (2): no rewinding; search forward from POS.
                    skip_rewind = true;
                }
            }
            if !skip_rewind {
                // Rewind to the start of the current composable run.
                while head < cur.char_pos {
                    let previous = cur;
                    if !cur.step_back(text) || !char_composable_p(cur.char_at(text)) {
                        cur = previous;
                        break;
                    }
                }
            }

            let scan_start = cur;
            let mut last: Option<(usize, usize, Value)> = None;
            while cur.char_pos < fore_check_limit {
                let trigger = cur;
                let rules = super::chartable::ct_lookup_with_symbols(
                    &self.table,
                    i64::from(trigger.char_at(text) as u32),
                    self.symbol_mode,
                )
                .unwrap_or(Value::NIL);
                let mut advanced_to_end = false;
                if !rules.is_nil() {
                    for rule in neovm_value::value::list_iter(rules) {
                        let Some(fields) = rule.as_vector_data() else {
                            continue;
                        };
                        if fields.len() != 3 {
                            continue;
                        }
                        let Some(lookback) = fields
                            .at(1)
                            .as_fixnum()
                            .and_then(|value| usize::try_from(value).ok())
                        else {
                            continue;
                        };
                        let Some(start) = trigger.char_pos.checked_sub(lookback) else {
                            continue;
                        };
                        if start < head {
                            continue;
                        }
                        if limit <= pos as i64 {
                            if (pos as i64) < start as i64 {
                                continue;
                            }
                        } else if limit <= start as i64 {
                            continue;
                        }
                        // Every rule that passes the gates is examined: GNU
                        // assigns the rule function's result to *gstring even
                        // when that result is nil.
                        last = None;
                        let Some(check_byte) =
                            step_back_utf8_chars(text.as_bytes(), trigger.byte_pos, lookback)
                        else {
                            continue;
                        };
                        let pattern_value = fields.at(0);
                        let match_len = if pattern_value.is_nil() {
                            1
                        } else {
                            let Some(pattern) = pattern_value.as_lisp_string() else {
                                continue;
                            };
                            let suffix = &text[check_byte..];
                            let Ok(Some(match_len)) =
                                super::regex::looking_at_lisp_pattern_length_with_syntax(
                                    pattern, suffix, &syntax,
                                )
                            else {
                                continue;
                            };
                            match_len
                        };
                        let end = start.saturating_add(match_len).min(tail);
                        if start >= end || trigger.char_pos >= end {
                            continue;
                        }
                        // GNU passes the matched rule's FUNC to
                        // `auto-composition-function` as its first
                        // argument (`autocmp_chars`, src/composite.c).
                        let Some(gstring) = shape(start, end, fields.at(2)) else {
                            continue;
                        };
                        last = Some((start, end, gstring));
                        let target = if (pos as i64) < limit {
                            (pos as i64) < end as i64
                        } else {
                            start as i64 <= pos as i64 && (pos as i64) < end as i64
                        };
                        if target {
                            return last;
                        }
                        let (end_byte, stepped) =
                            step_forward_utf8_chars(text.as_bytes(), check_byte, end - start);
                        cur = StrCursor {
                            char_pos: start + stepped,
                            byte_pos: end_byte,
                        };
                        advanced_to_end = true;
                        break;
                    }
                }
                if !advanced_to_end && !cur.step_forward(text) {
                    break;
                }
            }

            if (pos as i64) < limit {
                return None;
            }
            if let Some(found) = last {
                return Some(found);
            }
            if scan_start.char_pos == head {
                return None;
            }
            cur = scan_start;
            if !cur.step_back(text) {
                return None;
            }
        }
    }
}

/// The scan over a SLICE of a buffer's text.
///
/// `text` is the slice to examine and `char_offset` is the char index of its
/// first character within the whole text, so the spans come back in absolute
/// coordinates. This exists so a caller can scan what a window shows instead
/// of what a buffer holds: GNU never sweeps a whole buffer for compositions
/// (`composition_compute_stop_pos` searches from the current position toward a
/// bounded stop), and sweeping one costs time proportional to buffer size on
/// every frame.
///
/// A slice is NOT equivalent to the whole text at its edges: a rule may look
/// back up to [`MAX_AUTO_COMPOSITION_LOOKBACK`] characters, and a match may
/// run past the end. A caller wanting every span that STARTS in `a..b` must
/// pass a slice covering `a - MAX_AUTO_COMPOSITION_LOOKBACK .. b + (longest
/// match)` and filter, which is what the equivalence pin checks.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn automatic_composition_spans_in(
    buffer: &neovm_edit::buffer::Buffer,
    composition_function_table: Value,
    text: &str,
    char_offset: usize,
) -> Vec<AutomaticCompositionSpan> {
    automatic_composition_spans_in_with_symbols(
        buffer,
        composition_function_table,
        text,
        char_offset,
        neovm_value::tagged::SymbolMode::Bare,
    )
}

pub(crate) fn automatic_composition_spans_in_with_symbols(
    buffer: &neovm_edit::buffer::Buffer,
    composition_function_table: Value,
    text: &str,
    char_offset: usize,
    mode: neovm_value::tagged::SymbolMode,
) -> Vec<AutomaticCompositionSpan> {
    install_substrate_seams();
    AutomaticCompositionRules::new_with_symbols(buffer, composition_function_table, mode)
        .map(|rules| rules.spans_in(text, char_offset))
        .unwrap_or_default()
}

/// Step backward `chars` UTF-8 scalar values from `byte_pos` (which must lie
/// on a UTF-8 char boundary in `bytes`). Returns `None` if fewer than `chars`
/// scalar values precede `byte_pos`.
#[inline]
fn step_back_utf8_chars(bytes: &[u8], mut byte_pos: usize, mut chars: usize) -> Option<usize> {
    while chars > 0 {
        if byte_pos == 0 {
            return None;
        }
        byte_pos -= 1;
        while byte_pos > 0 && (bytes[byte_pos] & 0xC0) == 0x80 {
            byte_pos -= 1;
        }
        chars -= 1;
    }
    Some(byte_pos)
}

/// Step forward up to `max_chars` UTF-8 scalar values from `byte_pos` (which
/// must lie on a UTF-8 char boundary in `bytes`), clamping at `bytes.len()`.
/// Returns `(new_byte_pos, actual_chars_stepped)`.
#[inline]
fn step_forward_utf8_chars(bytes: &[u8], mut byte_pos: usize, max_chars: usize) -> (usize, usize) {
    let len = bytes.len();
    let mut stepped = 0usize;
    while stepped < max_chars && byte_pos < len {
        let lead = bytes[byte_pos];
        let width = if lead < 0x80 {
            1
        } else if lead < 0xE0 {
            2
        } else if lead < 0xF0 {
            3
        } else {
            4
        };
        byte_pos = (byte_pos + width).min(len);
        stepped += 1;
    }
    (byte_pos, stepped)
}

fn select_automatic_composition_spans(
    composition_function_table: Value,
    syntax: &dyn super::regex_emacs::SyntaxLookup,
    text: &str,
    char_offset: usize,
) -> Vec<AutomaticCompositionSpan> {
    if text.is_empty() {
        return Vec::new();
    }

    // GNU reads this table through `CHAR_TABLE_REF`, whose ASCII arm
    // (`CHAR_TABLE_REF_ASCII`) is a direct array index off `tbl->ascii`.
    // Nothing in this scan runs Lisp, so the table cannot change under it:
    // resolve its ASCII row once and index it. Every entry stays reachable
    // from the table itself, which is a root, so holding them here roots
    // nothing new.
    let ascii_rules: [Value; 128] = std::array::from_fn(|ch| {
        super::chartable::ct_lookup_with_symbols(
            &composition_function_table,
            ch as i64,
            syntax.symbol_mode(),
        )
        .unwrap_or(Value::NIL)
    });
    let any_ascii_rule = ascii_rules.iter().any(|rule| !rule.is_nil());
    // Composition-rule tracing rides RUST_LOG like every other diagnostic:
    // `RUST_LOG=neovm_core::emacs_core::text::composite=debug`.
    if tracing::enabled!(tracing::Level::DEBUG) {
        tracing::debug!(
            text_len = text.len(),
            rules_for_dash = ascii_rules.get(0x2D).map(|rule| !rule.is_nil()),
            rules_non_nil = ascii_rules.iter().filter(|rule| !rule.is_nil()).count(),
            "select composition spans: scan start"
        );
    }

    // Scan directly over UTF-8 bytes without allocating an O(text.len())
    // `byte_offsets: Vec<usize>` table. When no ASCII character has a
    // composition rule (the common default), ASCII runs are skipped in a
    // single byte-slice scan; lookbacks walk backward O(lookback) bytes only
    // at characters that actually carry rules.
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut spans = Vec::new();
    let mut committed_end = 0usize;
    let mut trigger_char = 0usize;
    let mut trigger_byte = 0usize;
    while trigger_byte < len {
        if !any_ascii_rule && bytes[trigger_byte] < 0x80 {
            match bytes[trigger_byte..].iter().position(|&b| b >= 0x80) {
                Some(skip) => {
                    trigger_byte += skip;
                    trigger_char += skip;
                }
                None => break,
            }
        }

        let lead = bytes[trigger_byte];
        let (char_len, rules) = if lead < 0x80 {
            (1usize, ascii_rules[lead as usize])
        } else {
            let Some(trigger_c) = text[trigger_byte..].chars().next() else {
                break;
            };
            let rules = super::chartable::ct_lookup_with_symbols(
                &composition_function_table,
                i64::from(trigger_c as u32),
                syntax.symbol_mode(),
            )
            .unwrap_or(Value::NIL);
            (trigger_c.len_utf8(), rules)
        };
        if rules.is_nil() {
            trigger_byte += char_len;
            trigger_char += 1;
            continue;
        }

        let mut matched = None;
        for rule in neovm_value::value::list_iter(rules) {
            let Some(fields) = rule.as_vector_data() else {
                continue;
            };
            if fields.len() != 3 {
                continue;
            }
            let Some(lookback) = fields
                .at(1)
                .as_fixnum()
                .and_then(|value| usize::try_from(value).ok())
            else {
                continue;
            };
            let Some(start_char) = trigger_char.checked_sub(lookback) else {
                continue;
            };
            if start_char < committed_end {
                continue;
            }
            let Some(start_byte) = step_back_utf8_chars(bytes, trigger_byte, lookback) else {
                continue;
            };

            let pattern_value = fields.at(0);
            let (end_byte, end_char) = if pattern_value.is_nil() {
                let (eb, stepped) = step_forward_utf8_chars(bytes, start_byte, 1);
                (eb, start_char + stepped)
            } else {
                let Some(pattern) = pattern_value.as_lisp_string() else {
                    continue;
                };
                let suffix = &text[start_byte..];
                let Ok(Some(match_len)) = super::regex::looking_at_lisp_pattern_length_with_syntax(
                    pattern, suffix, syntax,
                ) else {
                    continue;
                };
                let (eb, stepped) = step_forward_utf8_chars(bytes, start_byte, match_len);
                (eb, start_char + stepped)
            };
            if start_char < end_char && trigger_char < end_char {
                matched = Some((
                    AutomaticCompositionSpan::new(start_char + char_offset, end_char + char_offset),
                    end_char,
                    end_byte,
                ));
                break;
            }
        }

        if let Some((span, next_char, next_byte)) = matched {
            committed_end = next_char;
            trigger_char = next_char;
            trigger_byte = next_byte;
            spans.push(span);
        } else {
            trigger_byte += char_len;
            trigger_char += 1;
        }
    }
    spans
}

/// Lower one automatic composition exactly as GNU's terminal composer does.
///
/// `compose-gstring-for-terminal` (`lisp/composite.el`) gives every orphan
/// zero-width non-format character a space cell, replaces an orphan `Cf` with
/// a space, and attaches zero-width characters following a positive-width
/// character to that character's cell.  Neomacs terminals are UTF-8, so the
/// coding-system-unrepresentable branch of GNU's function is not applicable.
pub fn automatic_composition_for_terminal(text: &str) -> TerminalComposition {
    let chars = text.chars().collect::<Vec<_>>();
    let mut cells = Vec::new();
    let mut index = 0;
    let mut total_width = 0u16;

    while index < chars.len() {
        let ch = chars[index];
        let width = crate::encoding::char_width(ch);
        if width == 0 {
            let extenders =
                if unicode_general_category::get_general_category(ch) == GeneralCategory::Format {
                    Box::<str>::from("")
                } else {
                    Box::<str>::from(ch.to_string())
                };
            cells.push(TerminalCompositionCell {
                base: ' ',
                extenders,
                width_cols: 1,
                source_char_len: 1,
            });
            total_width = total_width.saturating_add(1);
            index += 1;
            continue;
        }

        let mut following = index + 1;
        while following < chars.len() && crate::encoding::char_width(chars[following]) == 0 {
            following += 1;
        }
        let extenders = chars[index + 1..following].iter().collect::<String>();
        let width_cols = u8::try_from(width).unwrap_or(u8::MAX);
        cells.push(TerminalCompositionCell {
            base: ch,
            extenders: extenders.into(),
            width_cols,
            source_char_len: u16::try_from(following - index).unwrap_or(u16::MAX),
        });
        total_width = total_width.saturating_add(u16::from(width_cols));
        index = following;
    }

    TerminalComposition {
        cells: cells.into_boxed_slice(),
        width_cols: total_width,
    }
}

/// GNU `char_composable_p` (src/composite.c:986-1005): characters of general
/// category C? (except ZWNJ, ZWJ and the tag characters) and the line and
/// paragraph separators are the only non-composable characters.  This is a
/// property of the character, not of whether the composition-function-table
/// currently has a rule for it.
fn char_composable_code_p(code: u32) -> bool {
    use neovm_value::emacs_char::{UnicodeCategory, char_general_category};

    // GNU uses `c >= ' '` before consulting the category table.
    if code < ' ' as u32 {
        return false;
    }
    if code == 0x200C || code == 0x200D {
        return true;
    }
    if (0xE0020..=0xE007F).contains(&code) {
        return true;
    }
    char_general_category(code)
        .is_some_and(|category| category <= UnicodeCategory::SpaceSeparator as i64)
}

fn char_composable_p(ch: char) -> bool {
    char_composable_code_p(ch as u32)
}

/// The shared gates of GNU automatic composition (src/composite.c):
/// multibyte text, `auto-composition-mode` enabled, and a window to compose
/// for.
///
/// GNU has two sources for that window. The display code composes for the
/// window it lays out (`it->w`, passed to `autocmp_chars`), whether or not
/// that window shows the buffer: `buffer-text-pixel-size` measures a hidden
/// buffer. Such a caller runs a PASS, which owns its window.
/// `Ffind_composition_internal` has no window, so `find_automatic_composition`
/// takes the one displaying the current buffer
/// (`Fget_buffer_window (Fcurrent_buffer (), Qnil)`) and finds nothing when
/// there is none.
///
/// GNU's `inhibit_auto_composition` (src/composite.c:1008-1022) also disables
/// composition when `auto-composition-mode` is a string equal to the selected
/// terminal's `tty-type`; that check runs in
/// `TextHost::composition_font_or_frame_at` where terminal state lives.
fn automatic_composition_enabled<H: TextHost>(
    ctx: &H,
    pass: Option<&H::CompositionFontPass>,
    multibyte: bool,
) -> bool {
    multibyte
        && (pass.is_some() || ctx.current_buffer_is_displayed())
        && !ctx
            .visible_variable_value_or_nil(neovm_value::intern::intern("auto-composition-mode"))
            .is_nil()
}

/// Outcome of probing the gstring cache for one automatic-composition rule
/// match before deciding whether Lisp (`auto-composition-function`) must run.
enum GstringCacheProbe {
    /// A cached shaped gstring was found (no Lisp execution required).
    Hit(Value),
    /// Cache miss: invoking `auto-composition-function` with this font/frame
    /// object is required to shape (or reject) the match.
    NeedsLisp(Value),
    /// No font or gstring could be obtained (treat as rule non-match without
    /// running Lisp).
    Unavailable,
}

/// Probe the shaped-gstring cache without allocating or filling `gstring_work`
/// twice on a cache miss, matching GNU `autocmp_chars`'s cache-hit fast path
/// (`src/composite.c:929-973`).
fn probe_cached_composition_gstring<H: TextHost>(
    ctx: &mut H,
    pass: Option<&mut H::CompositionFontPass>,
    start: i64,
    end: i64,
    string: Value,
) -> GstringCacheProbe {
    let Some(font) = ctx.composition_font_or_frame_at(pass, start, string) else {
        return GstringCacheProbe::Unavailable;
    };
    let Ok(codes) = extract_gstring_codes(ctx, Value::fixnum(start), Value::fixnum(end), string)
    else {
        return GstringCacheProbe::Unavailable;
    };
    let header_head = gstring_header_head(font);
    if let Some(cached) =
        ctx.composition_gstring_cache_lookup_header_codes(header_head, codes.as_slice())
        && cached
            .as_vector_data()
            .and_then(|slots| slots.get(1))
            .is_some_and(|id| !id.is_nil())
    {
        return GstringCacheProbe::Hit(cached);
    }
    GstringCacheProbe::NeedsLisp(font)
}

/// Build and shape the gstring of one composition as GNU's `autocmp_chars`
/// does (src/composite.c:929-984): resolve `font_object` natively (the
/// displaying window's frame on non-window/TTY frames, or the resolved font
/// object on graphical frames — never by calling Lisp `font-at`), consult
/// `composition-get-gstring`, and when the gstring has no cached ID call
/// `auto-composition-function` with the matched rule's FUNC.
///
/// A font or shaping failure yields `None`, matching `autocmp_chars`'s nil
/// return that keeps GNU's scan moving to the next candidate.  One
/// simplification against `autocmp_chars` is deliberate: on graphical frames
/// the font comes from the composition start rather than GNU's whole-range
/// `font_range` walk (equivalent whenever one face covers the composition).
fn shape_composition_gstring<H: TextHost>(
    ctx: &mut H,
    mut pass: Option<&mut H::CompositionFontPass>,
    start: i64,
    end: i64,
    func: Value,
    string: Value,
) -> Option<Value> {
    let font = match probe_cached_composition_gstring(ctx, pass.as_deref_mut(), start, end, string)
    {
        GstringCacheProbe::Hit(gstring) => return Some(gstring),
        GstringCacheProbe::Unavailable => return None,
        GstringCacheProbe::NeedsLisp(font) => font,
    };
    // GNU `autocmp_chars` runs the default `auto-composition-function`
    // (`auto-compose-chars`) with the matched rule's FUNC and the metric-
    // filled gstring; that default builds/looks up the gstring and calls
    // FUNC, which decides whether to shape (compose-gstring-for-graphic's
    // lone-mark branch only sets an adjustment, and non-window frames pass
    // `win->frame` so `auto-compose-chars` runs `compose-gstring-for-terminal`).
    // Calling `font-shape-gstring` directly here would skip both the user's
    // buffer-local function and the rule's non-shaping / terminal branches.
    let auto_composition =
        ctx.visible_variable_value_or_nil(neovm_value::intern::intern("auto-composition-function"));
    tracing::debug!(
        target: "neovm_text::composition_search",
        start,
        font_object = font.is_font_object(),
        auto_composition_nil = auto_composition.is_nil(),
        auto_composition_kind = ?auto_composition.kind(),
        "autocmp shape"
    );
    if auto_composition.is_nil() {
        return None;
    }
    // Invalidate the caller's composition font-resolution pass before
    // entering Lisp so side effects on faces, remappings, overlays, or
    // variables are observed by its next lookup. Re-entrant composition
    // probes inside the rule run without a pass.
    if let Some(pass) = pass {
        H::invalidate_composition_font_pass(pass);
    }
    // GNU `autocmp_chars` uses `safe_calln` (`src/composite.c:941, 976-982`),
    // not `eval`, with `record_unwind_save_match_data` and point saved on
    // buffer compositions. `call_auto_composition_function` invokes `apply`
    // directly with preserved match data and saved excursion without building
    // a quoted Lisp form.
    //
    // DIRECTION is Qnil on purpose.  The `find-composition-internal` subr
    // matches GNU `Ffind_composition_internal`, which passes Qnil.  The
    // layout snapshot resolver also reaches this builder (Neo's display
    // path), and it passes Qnil too, whereas GNU's `composition_reseat_it`
    // derives the direction from the run's bidi level (even -> L2R, odd ->
    // R2L, below zero -> nil).  HarfBuzz normally guesses the same direction
    // from the script, so Arabic and Hebrew agree; Common/Inherited-script
    // clusters on odd levels diverge.  That pre-existing display-path gap is
    // named N-autocmp-direction.
    ctx.call_auto_composition_function(auto_composition, func, start, end, font, string)
}

/// The string-arm automatic composition search: GNU
/// `find_automatic_composition` for `Ffind_composition_internal`'s string
/// case (`src/composite.c:2071-2081`).  `pos` and `limit` are in the string's
/// 0-based coordinates, as the caller received them.
fn find_automatic_composition_in_string<H: TextHost>(
    ctx: &mut H,
    string: Value,
    text: &str,
    multibyte: bool,
    pos: usize,
    limit: i64,
) -> Option<(i64, i64, Value)> {
    if !automatic_composition_enabled(ctx, None, multibyte) {
        return None;
    }
    let table = ctx
        .visible_variable_value_or_nil(neovm_value::intern::intern("composition-function-table"));
    let rules = {
        let buf = ctx.buffers().current_buffer()?;
        AutomaticCompositionRules::new(&buf, table)?
    };
    let limit = (limit >= 0).then_some(limit);
    let mut shape = |start: usize, end: usize, func: Value| {
        shape_composition_gstring(ctx, None, start as i64, end as i64, func, string)
    };
    rules
        .find_automatic_composition(text, pos, limit, 0, &mut shape)
        .map(|(start, end, gstring)| (start as i64, end as i64, gstring))
}

/// The buffer-arm automatic composition search: GNU
/// `find_automatic_composition` for `Ffind_composition_internal`'s nil-string
/// case (`src/composite.c:1641-1845`). `pos` and `to` are buffer positions
/// (1-based; `to` negative means "at POS").
///
/// Walks buffer bytes in place via [`BufferCursor`] with zero heap allocation
/// on lines without composition triggers, slicing buffer text for regex
/// matching only when a trigger character has a non-nil entry in
/// `composition-function-table`.
fn find_automatic_composition_in_buffer<H: TextHost>(
    ctx: &mut H,
    pass: Option<&mut H::CompositionFontPass>,
    pos: i64,
    to: i64,
) -> Option<(i64, i64, Value)> {
    let (begv, zv, multibyte) = {
        let buf = ctx.buffers().current_buffer()?;
        (
            buf.point_min_lisp_char_pos().as_i64(),
            buf.point_max_lisp_char_pos().as_i64(),
            buf.get_multibyte(),
        )
    };
    if !automatic_composition_enabled(ctx, pass.as_deref(), multibyte) || pos < begv || pos >= zv {
        return None;
    }
    let table = ctx
        .visible_variable_value_or_nil(neovm_value::intern::intern("composition-function-table"));
    let rules = {
        let buf = ctx.buffers().current_buffer()?;
        AutomaticCompositionRules::new(&buf, table)?
    };
    let root_mark = ctx.save_specpdl_roots();
    for root in rules.gc_roots() {
        ctx.push_specpdl_root(root);
    }
    let rule_list_slot = ctx.push_specpdl_root_slot(Value::NIL);
    let last_gstring_slot = ctx.push_specpdl_root_slot(Value::NIL);
    let result = find_automatic_composition_in_buffer_rooted(
        ctx,
        pass,
        pos,
        to,
        begv,
        zv,
        rules,
        &rule_list_slot,
        &last_gstring_slot,
    );
    ctx.restore_specpdl_roots(root_mark);
    result
}

#[allow(clippy::too_many_arguments)]
fn find_automatic_composition_in_buffer_rooted<H: TextHost>(
    ctx: &mut H,
    mut pass: Option<&mut H::CompositionFontPass>,
    pos: i64,
    to: i64,
    mut begv: i64,
    mut zv: i64,
    rules: AutomaticCompositionRules,
    rule_list_slot: &H::RootSlot,
    last_gstring_slot: &H::RootSlot,
) -> Option<(i64, i64, Value)> {
    let syntax = super::regex_emacs::BufferSyntaxLookup {
        syntax_table: rules.syntax,
        category_table: rules.category,
        word_boundary: super::regex_emacs::WordBoundaryLookup::default()
            .with_symbol_mode(rules.symbol_mode),
        case_table: super::casetab::CaseTableOverride::standard_with_symbols(rules.symbol_mode),
    };

    let (mut begv_byte, mut zv_byte, head, mut cur) = {
        let buf = ctx.buffers().current_buffer()?;
        let begv_byte = buf.lisp_pos_to_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(begv));
        let zv_byte = buf.lisp_pos_to_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(zv));
        let pos_cursor = BufferCursor::at_char_pos(buf, pos);
        let mut head_cursor = pos_cursor;
        while head_cursor.byte_pos > begv_byte {
            match buf
                .char_before_emacs_byte_pos(head_cursor.byte_pos)
                .map(EmacsChar::code)
            {
                Some(0x0A) | None => break,
                Some(_) => {
                    if !head_cursor.step_back(buf, begv_byte) {
                        break;
                    }
                }
            }
        }
        (begv_byte, zv_byte, head_cursor.char_pos, pos_cursor)
    };

    let limit = if to >= 0 { to.min(zv) } else { pos };
    let mut tail = zv;
    let mut fore_check_limit = if limit <= pos {
        (pos + 1 + MAX_AUTO_COMPOSITION_LOOKBACK as i64).min(tail)
    } else {
        (limit + MAX_AUTO_COMPOSITION_LOOKBACK as i64).min(tail)
    };

    loop {
        let mut skip_rewind = false;
        let scan_start = {
            let buf = ctx.buffers().current_buffer()?;
            let cur_code = cur.char_code_at(buf)?;
            if !char_composable_code_p(cur_code) {
                if limit <= pos {
                    loop {
                        if cur.char_pos <= limit || !cur.step_back(buf, begv_byte) {
                            return None;
                        }
                        if char_composable_code_p(cur.char_code_at(buf)?) {
                            break;
                        }
                    }
                    fore_check_limit = (cur.char_pos + 1).min(tail);
                } else {
                    skip_rewind = true;
                }
            }
            if !skip_rewind {
                while head < cur.char_pos {
                    let previous = cur;
                    if !cur.step_back(buf, begv_byte)
                        || !cur.char_code_at(buf).is_some_and(char_composable_code_p)
                    {
                        cur = previous;
                        break;
                    }
                }
            }
            cur
        };

        let mut last: Option<(i64, i64, Value)> = None;
        ctx.set_specpdl_root_slot(last_gstring_slot, Value::NIL);
        let mut need_adjustment = false;
        while cur.char_pos < fore_check_limit {
            let (mut trigger, trigger_code) = {
                let buf = ctx.buffers().current_buffer()?;
                let Some(code) = cur.char_code_at(buf) else {
                    break;
                };
                (cur, code)
            };
            if trigger_code == '\n' as u32 {
                if limit <= pos {
                    break;
                }
                let buf = ctx.buffers().current_buffer()?;
                if !cur.step_forward(buf, zv_byte) {
                    break;
                }
                continue;
            }
            let rule_list = super::chartable::ct_lookup_with_symbols(
                &rules.table,
                i64::from(trigger_code),
                rules.symbol_mode,
            )
            .unwrap_or(Value::NIL);
            ctx.set_specpdl_root_slot(rule_list_slot, rule_list);
            let mut advanced_to_end = false;
            if !rule_list.is_nil() {
                for rule in neovm_value::value::list_iter(rule_list) {
                    let Some(fields) = rule.as_vector_data() else {
                        continue;
                    };
                    if fields.len() != 3 {
                        continue;
                    }
                    let Some(lookback) = fields
                        .at(1)
                        .as_fixnum()
                        .and_then(|value| i64::try_from(value).ok())
                        .filter(|&v| v >= 0)
                    else {
                        continue;
                    };
                    let start = trigger.char_pos - lookback;
                    if start < head {
                        continue;
                    }
                    if limit <= pos {
                        if pos < start {
                            continue;
                        }
                    } else if limit <= start {
                        continue;
                    }
                    last = None;
                    ctx.set_specpdl_root_slot(last_gstring_slot, Value::NIL);
                    let pattern_value = fields.at(0);
                    let match_len = if pattern_value.is_nil() {
                        1i64
                    } else {
                        let Some(pattern) = pattern_value.as_lisp_string() else {
                            continue;
                        };
                        let suffix = {
                            let buf = ctx.buffers().current_buffer()?;
                            let mut check = trigger;
                            let mut steps = lookback;
                            let mut ok = true;
                            while steps > 0 {
                                if !check.step_back(buf, begv_byte) {
                                    ok = false;
                                    break;
                                }
                                steps -= 1;
                            }
                            if !ok {
                                continue;
                            }
                            let mut line_end_byte = check.byte_pos;
                            while line_end_byte < zv_byte {
                                match buf
                                    .char_after_emacs_byte_pos(line_end_byte)
                                    .map(EmacsChar::code)
                                {
                                    Some(0x0A) | None => break,
                                    Some(code) if char::from_u32(code).is_none() => break,
                                    Some(_) => {
                                        let Some(len) =
                                            buf.char_after_emacs_byte_len(line_end_byte)
                                        else {
                                            break;
                                        };
                                        line_end_byte = line_end_byte.add_len(len);
                                    }
                                }
                            }
                            if line_end_byte <= check.byte_pos {
                                continue;
                            }
                            let slice_str = buf.buffer_substring_lisp_string_range(
                                EmacsByteRange::new(check.byte_pos, line_end_byte),
                            );
                            let Some(utf8) = slice_str.as_utf8_str() else {
                                continue;
                            };
                            utf8.to_owned()
                        };
                        let Ok(Some(match_len)) =
                            super::regex::looking_at_lisp_pattern_length_with_syntax(
                                pattern, &suffix, &syntax,
                            )
                        else {
                            continue;
                        };
                        match_len as i64
                    };
                    let end = start.saturating_add(match_len).min(tail);
                    if start >= end || trigger.char_pos >= end {
                        continue;
                    }
                    let gstring = shape_composition_gstring(
                        ctx,
                        pass.as_deref_mut(),
                        start,
                        end,
                        fields.at(2),
                        Value::NIL,
                    );
                    need_adjustment = true;
                    // Refresh cached buffer bounds in case Lisp mutated or narrowed
                    // the buffer while running `auto-composition-function`.
                    {
                        let Some(buf) = ctx.buffers().current_buffer() else {
                            return None;
                        };
                        begv = buf.point_min_lisp_char_pos().as_i64();
                        zv = buf.point_max_lisp_char_pos().as_i64();
                        begv_byte = buf.lisp_pos_to_emacs_byte_pos(
                            neovm_edit::buffer::LispCharPos1::new(begv),
                        );
                        zv_byte = buf
                            .lisp_pos_to_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(zv));
                        tail = zv;
                        fore_check_limit = fore_check_limit.min(tail);
                    }
                    let Some(gstring) = gstring else {
                        let Some(buf) = ctx.buffers().current_buffer() else {
                            return None;
                        };
                        if cur.char_pos < begv || cur.char_pos >= zv {
                            return None;
                        }
                        cur = BufferCursor::at_char_pos(buf, cur.char_pos);
                        trigger = cur;
                        continue;
                    };
                    last = Some((start, end, gstring));
                    ctx.set_specpdl_root_slot(last_gstring_slot, gstring);
                    let target = if pos < limit {
                        pos < end
                    } else {
                        start <= pos && pos < end
                    };
                    if target {
                        return last;
                    }
                    let Some(buf) = ctx.buffers().current_buffer() else {
                        return None;
                    };
                    let next_pos = end.clamp(begv, zv);
                    cur = BufferCursor::at_char_pos(buf, next_pos);
                    advanced_to_end = true;
                    break;
                }
            }
            if !advanced_to_end {
                let buf = ctx.buffers().current_buffer()?;
                if !cur.step_forward(buf, zv_byte) {
                    break;
                }
            }
        }

        if pos < limit {
            return None;
        }
        if let Some(found) = last {
            return Some(found);
        }
        if scan_start.char_pos <= head {
            return None;
        }
        let buf = ctx.buffers().current_buffer()?;
        if need_adjustment {
            if scan_start.char_pos < begv || scan_start.char_pos > zv {
                return None;
            }
            cur = BufferCursor::at_char_pos(buf, scan_start.char_pos);
        } else {
            cur = scan_start;
        }
        if !cur.step_back(buf, begv_byte) {
            return None;
        }
    }
}

/// Outcome of sweeping one line's automatic-composition targets in a single
/// forward pass.
enum LineSweepOutcome {
    /// Every target on the line was resolved without invoking Lisp.
    Completed,
    /// Stop the fast sweep and resolve `line_targets[next_idx..]` via exact
    /// per-target `find_composition_internal`, refreshing cached rules afterward.
    FallbackFrom(usize),
}

/// Pre-decoded ASCII fast table for `composition-function-table` used across
/// lines while no Lisp composition callback executes.
struct AsciiCompositionRules {
    entries: [Value; 128],
    any_ascii_rule: bool,
}

impl AsciiCompositionRules {
    fn from_rules(rules: AutomaticCompositionRules) -> Self {
        let entries: [Value; 128] = std::array::from_fn(|ch| {
            super::chartable::ct_lookup_with_symbols(&rules.table, ch as i64, rules.symbol_mode)
                .unwrap_or(Value::NIL)
        });
        let any_ascii_rule = entries.iter().any(|entry| !entry.is_nil());
        Self {
            entries,
            any_ascii_rule,
        }
    }
}

/// Resolve one target 0-based start via exact `find_composition_internal`,
/// invoking `on_resolved(start_0, gstring)` only when an automatic composition
/// starts at `start_0 + 1`.
fn resolve_single_automatic_target<H: TextHost>(
    ctx: &mut H,
    pass: &mut H::CompositionFontPass,
    start_0: usize,
    on_resolved: &mut impl FnMut(&mut H, usize, Value),
) {
    let pos_1 = start_0 as i64 + 1;
    let Ok(result) = find_composition_internal_in_pass(
        ctx,
        Some(pass),
        &[Value::fixnum(pos_1), Value::NIL, Value::NIL, Value::NIL],
    ) else {
        return;
    };
    if !result.is_cons() || result.cons_car().as_int() != Some(pos_1) {
        return;
    }
    let rest = result.cons_cdr();
    if !rest.is_cons() {
        return;
    }
    let gstring = rest.cons_cdr().cons_car();
    if gstring.is_vector() {
        on_resolved(ctx, start_0, gstring);
    }
}

/// Resolve automatic-composition gstrings for a sorted slice of 0-based target
/// span starts in the current buffer, sweeping each touched line once in
/// `O(line_len + spans)` instead of `O(spans * line_len)` and `O(spans^2)`
/// shape probes.
///
/// Semantics match calling `(find-composition-internal (1+ start) nil nil nil)`
/// for each target start in order: stored `composition` text properties take
/// precedence, rewind/lookback/rule order follow GNU
/// `find_automatic_composition`, and any Lisp callback execution (cache miss)
/// or non-monotonic rule start falls back cleanly to exact per-target
/// `find_composition_internal`.
#[doc(hidden)]
pub fn resolve_automatic_composition_gstrings_in_buffer<H: TextHost>(
    ctx: &mut H,
    pass: &mut H::CompositionFontPass,
    target_starts_0: &[usize],
    mut on_resolved: impl FnMut(&mut H, usize, Value),
) {
    if target_starts_0.is_empty() {
        return;
    }
    let comp = composition_prop_symbol();
    let mut cached_rules: Option<(AutomaticCompositionRules, AsciiCompositionRules)> = None;
    let mut idx = 0usize;

    while idx < target_starts_0.len() {
        let first_start_0 = target_starts_0[idx];
        let (begv, zv, multibyte) = {
            let Some(buf) = ctx.buffers().current_buffer() else {
                return;
            };
            (
                buf.point_min_lisp_char_pos().as_i64(),
                buf.point_max_lisp_char_pos().as_i64(),
                buf.get_multibyte(),
            )
        };
        if !automatic_composition_enabled(ctx, Some(&*pass), multibyte) {
            return;
        }
        let first_pos_1 = first_start_0 as i64 + 1;
        if first_pos_1 < begv || first_pos_1 >= zv {
            idx += 1;
            continue;
        }

        // Refresh rules table if not yet built or invalidated by a Lisp callback.
        let (rules, ascii_rules) = match cached_rules.take() {
            Some(pair) => pair,
            None => {
                let table = ctx.visible_variable_value_or_nil(neovm_value::intern::intern(
                    "composition-function-table",
                ));
                let Some(rules) = ctx
                    .buffers()
                    .current_buffer()
                    .and_then(|buf| AutomaticCompositionRules::new(&buf, table))
                else {
                    return;
                };
                let ascii = AsciiCompositionRules::from_rules(rules);
                (rules, ascii)
            }
        };

        // Locate the line containing `first_start_0` using byte-stepping and
        // collect every consecutive target that lies on the same line and is
        // not covered by a stored `composition` text property.
        let line_batch = {
            let Some(buf) = ctx.buffers().current_buffer() else {
                return;
            };
            let begv_byte =
                buf.lisp_pos_to_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(begv));
            let zv_byte = buf.lisp_pos_to_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(zv));
            let first_byte =
                buf.lisp_pos_to_emacs_byte_pos(neovm_edit::buffer::LispCharPos1::new(first_pos_1));
            let mut head_byte = first_byte;
            while head_byte > begv_byte {
                match buf.char_before_emacs_byte_pos(head_byte) {
                    None => break,
                    Some(ch) if ch == '\n' => break,
                    Some(_) => {
                        let Some(len) = buf.char_before_emacs_byte_len(head_byte) else {
                            break;
                        };
                        head_byte = head_byte.saturating_sub_len(len);
                    }
                }
            }
            let mut end_byte = first_byte;
            while end_byte < zv_byte {
                match buf.char_after_emacs_byte_pos(end_byte) {
                    None => break,
                    Some(ch) if ch == '\n' => break,
                    Some(_) => {
                        let Some(len) = buf.char_after_emacs_byte_len(end_byte) else {
                            break;
                        };
                        end_byte = end_byte.add_len(len);
                    }
                }
            }
            let head_0 = buf
                .emacs_byte_pos_to_lisp_char_pos(head_byte)
                .to_char_pos()
                .get();
            let line_end_0 = buf
                .emacs_byte_pos_to_lisp_char_pos(end_byte)
                .to_char_pos()
                .get();
            // The first target is always one of the group, also when it is
            // the newline, so every turn of the outer loop gets further.
            let rest = &target_starts_0[idx + 1..];
            let group_end = idx
                + 1
                + rest
                    .iter()
                    .take_while(|&start| (head_0..line_end_0).contains(start))
                    .count();
            // Collect non-stored-composition relative targets on this line.
            let has_any_composition_prop =
                !buf.text_props_can_prove_name_absent_without_plist_read(comp);
            let mut rel_targets = Vec::with_capacity(group_end - idx);
            for &target_0 in &target_starts_0[idx..group_end] {
                if has_any_composition_prop {
                    let (prop, _, _) =
                        buf.get_property_run_at_char_pos(CharPos0::new(target_0), comp);
                    if prop.is_some_and(|p| !p.is_nil()) {
                        continue;
                    }
                }
                let rel = target_0 - head_0;
                if rel_targets.last().copied() != Some(rel) {
                    rel_targets.push(rel);
                }
            }
            // A line with a raw byte is no UTF-8 text.
            let text = buf
                .buffer_substring_lisp_string_range(EmacsByteRange::new(head_byte, end_byte))
                .as_utf8_str()
                .map(str::to_owned);
            (group_end, head_0, rel_targets, text)
        };

        let (group_end, head_0, rel_targets, utf8_text) = line_batch;
        idx = group_end;
        if rel_targets.is_empty() {
            cached_rules = Some((rules, ascii_rules));
            continue;
        }

        let outcome = match utf8_text {
            Some(text) => sweep_line_automatic_compositions(
                ctx,
                pass,
                rules,
                &ascii_rules,
                &text,
                head_0,
                &rel_targets,
                &mut on_resolved,
            ),
            None => LineSweepOutcome::FallbackFrom(0),
        };

        match outcome {
            LineSweepOutcome::Completed => {
                cached_rules = Some((rules, ascii_rules));
            }
            LineSweepOutcome::FallbackFrom(next_idx) => {
                for &rel in &rel_targets[next_idx..] {
                    resolve_single_automatic_target(ctx, pass, head_0 + rel, &mut on_resolved);
                }
                // Fallback may have invoked Lisp via `find_composition_internal`;
                // always refresh cached rules before the next line.
                cached_rules = None;
            }
        }
    }
}

fn sweep_line_automatic_compositions<H: TextHost>(
    ctx: &mut H,
    pass: &mut H::CompositionFontPass,
    rules: AutomaticCompositionRules,
    ascii_rules: &AsciiCompositionRules,
    text: &str,
    head_0: usize,
    rel_targets: &[usize],
    on_resolved: &mut impl FnMut(&mut H, usize, Value),
) -> LineSweepOutcome {
    let Some(&last_target) = rel_targets.last() else {
        return LineSweepOutcome::Completed;
    };
    let mut byte_offsets = Vec::with_capacity(text.len() + 1);
    byte_offsets.extend(text.char_indices().map(|(offset, _)| offset));
    byte_offsets.push(text.len());
    let char_count = byte_offsets.len() - 1;
    if last_target >= char_count {
        return LineSweepOutcome::FallbackFrom(0);
    }

    let char_at = |index: usize| -> char {
        text[byte_offsets[index]..]
            .chars()
            .next()
            .expect("character index is inside the scanned line")
    };

    // Require one contiguous composable run covering `0..=last_target`. Any
    // control character inside the line triggers the exact single-target
    // fallback so rewind boundaries are guaranteed identical to GNU.
    for index in 0..=last_target {
        if !char_composable_p(char_at(index)) {
            return LineSweepOutcome::FallbackFrom(0);
        }
    }

    let syntax = super::regex_emacs::BufferSyntaxLookup {
        syntax_table: rules.syntax,
        category_table: rules.category,
        word_boundary: super::regex_emacs::WordBoundaryLookup::default()
            .with_symbol_mode(rules.symbol_mode),
        case_table: super::casetab::CaseTableOverride::standard_with_symbols(rules.symbol_mode),
    };
    let head_1 = head_0 as i64 + 1;
    let tail = char_count;
    let fore_check_limit = (last_target + 1 + MAX_AUTO_COMPOSITION_LOOKBACK).min(tail);
    let bytes = text.as_bytes();

    let mut cur = 0usize;
    let mut target_idx = 0usize;

    while target_idx < rel_targets.len() && cur < fore_check_limit {
        let current_target = rel_targets[target_idx];
        let byte_pos = byte_offsets[cur];
        let lead = bytes[byte_pos];

        let trigger_rules = if lead < 0x80 {
            if !ascii_rules.any_ascii_rule {
                cur += 1;
                continue;
            }
            ascii_rules.entries[lead as usize]
        } else {
            super::chartable::ct_lookup_with_symbols(
                &rules.table,
                i64::from(char_at(cur) as u32),
                rules.symbol_mode,
            )
            .unwrap_or(Value::NIL)
        };

        let mut advanced_to_end = false;
        if !trigger_rules.is_nil() {
            for rule in neovm_value::value::list_iter(trigger_rules) {
                let Some(fields) = rule.as_vector_data() else {
                    continue;
                };
                if fields.len() != 3 {
                    continue;
                }
                let Some(lookback) = fields
                    .at(1)
                    .as_fixnum()
                    .and_then(|value| usize::try_from(value).ok())
                else {
                    continue;
                };
                let Some(start) = cur.checked_sub(lookback) else {
                    continue;
                };
                if start > current_target {
                    return LineSweepOutcome::FallbackFrom(target_idx);
                }
                let pattern_value = fields.at(0);
                let match_len = if pattern_value.is_nil() {
                    1
                } else {
                    let Some(pattern) = pattern_value.as_lisp_string() else {
                        continue;
                    };
                    let suffix = &text[byte_offsets[start]..];
                    let Ok(Some(match_len)) =
                        super::regex::looking_at_lisp_pattern_length_with_syntax(
                            pattern, suffix, &syntax,
                        )
                    else {
                        continue;
                    };
                    match_len
                };
                let end = start.saturating_add(match_len).min(tail);
                if start >= end || cur >= end {
                    continue;
                }
                // Only consume cached gstrings inside the line sweep; on any
                // cache miss that needs Lisp (`auto-composition-function`),
                // hand off to `resolve_single_automatic_target` BEFORE invoking
                // Lisp so `auto-compose-chars` runs at most once per target and
                // arbitrary Lisp side effects are handled by GNU's exact path.
                let gstring = match probe_cached_composition_gstring(
                    ctx,
                    Some(&mut *pass),
                    head_1 + start as i64,
                    head_1 + end as i64,
                    Value::NIL,
                ) {
                    GstringCacheProbe::Hit(gstring) => gstring,
                    GstringCacheProbe::NeedsLisp(_) => {
                        return LineSweepOutcome::FallbackFrom(target_idx);
                    }
                    GstringCacheProbe::Unavailable => continue,
                };
                if start <= current_target && current_target < end {
                    if start == current_target {
                        on_resolved(ctx, head_0 + start, gstring);
                    }
                    target_idx += 1;
                    if target_idx < rel_targets.len() && rel_targets[target_idx] < end {
                        return LineSweepOutcome::FallbackFrom(target_idx);
                    }
                }
                cur = end;
                advanced_to_end = true;
                break;
            }
        }
        if !advanced_to_end {
            cur += 1;
        }
    }

    if target_idx < rel_targets.len() {
        LineSweepOutcome::FallbackFrom(target_idx)
    } else {
        LineSweepOutcome::Completed
    }
}

/// `(find-composition-internal POS LIMIT STRING DETAIL-P)`
///
/// GNU `Ffind_composition_internal` (`src/composite.c:2040-2095`): describe the
/// composition at or nearest to POS. With DETAIL-P nil, returns
/// `(FROM TO VALID-P)` for stored compositions or `(FROM TO GSTRING)` for
/// automatic compositions; otherwise `(FROM TO COMPONENTS RELATIVE-P MOD-FUNC
/// WIDTH)` for stored compositions or `(FROM TO GSTRING)` for automatic ones.
#[doc(hidden)]
pub fn find_composition_internal<H: TextHost>(ctx: &mut H, args: &[Value]) -> EvalResult {
    find_composition_internal_in_pass(ctx, None, args)
}

/// [`find_composition_internal`] inside the caller's composition font PASS,
/// when it runs one.
fn find_composition_internal_in_pass<H: TextHost>(
    ctx: &mut H,
    mut pass: Option<&mut H::CompositionFontPass>,
    args: &[Value],
) -> EvalResult {
    expect_args("find-composition-internal", &args, 4)?;
    expect_integer_or_marker_p(&args[0])?;
    if !args[1].is_nil() {
        expect_integer_or_marker_p(&args[1])?;
    }
    if !args[2].is_nil() && !args[2].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[2]],
        ));
    }
    let detail = !args[3].is_nil();
    let pos = integer_value(&args[0]);
    let limit = if args[1].is_nil() {
        -1
    } else {
        integer_value(&args[1])
    };
    let comp = composition_prop_symbol();

    let found = if let Some(text) = ctx.lisp_string(args[2]) {
        let len = text.schars() as i64;
        if pos < 0 || pos > len {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![args[2], Value::fixnum(pos)],
            ));
        }
        let table = get_string_text_properties_table_for_value(args[2]).unwrap_or_default();
        let run_at = |charpos: i64| -> Option<(i64, i64, Value)> {
            if charpos < 0 || charpos >= len {
                return None;
            }
            let (prop, s, e) = table.get_property_run_at_char_pos(
                CharPos0::new(charpos as usize),
                comp,
                len as usize,
            );
            match prop {
                Some(p) if !p.is_nil() => Some((s.get() as i64, e.get() as i64, p)),
                _ => None,
            }
        };
        // STRING positions are 0-based.  Stored composition properties take
        // precedence over automatic composition, as in GNU `src/composite.c:2071-2081`.
        if let Some((start, end, property)) = run_at(pos) {
            Some(LocatedComposition::Stored {
                start,
                end,
                property,
            })
        } else {
            let text_str = text.as_utf8_str().map(str::to_owned).unwrap_or_default();
            find_automatic_composition_in_string(
                ctx,
                args[2],
                &text_str,
                text.is_multibyte(),
                pos as usize,
                limit,
            )
            .map(|(start, end, gstring)| LocatedComposition::Automatic {
                start,
                end,
                gstring,
            })
        }
    } else {
        let (begv, zv) = {
            let Some(buf) = ctx.buffers().current_buffer() else {
                return Err(signal(
                    LispCondition::ArgsOutOfRange,
                    vec![Value::NIL, Value::fixnum(pos)],
                ));
            };
            (
                buf.point_min_lisp_char_pos().as_i64(),
                buf.point_max_lisp_char_pos().as_i64(),
            )
        };
        if pos < begv || pos > zv {
            let handle = ctx
                .buffers()
                .current_buffer()
                .map(|b| Value::make_buffer(b.id()))
                .unwrap_or(Value::NIL);
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![handle, Value::fixnum(pos)],
            ));
        }
        let to = if limit < 0 { -1 } else { limit.clamp(begv, zv) };
        let stored = {
            let buf = ctx
                .buffers()
                .current_buffer()
                .expect("checked current buffer");
            find_composition_in_buffer(buf, begv, zv, pos, to, comp)
        };
        match stored {
            // A stored run that does not cover POS still wins unless an
            // automatic composition sits strictly closer to POS (GNU
            // Ffind_composition_internal's second branch).
            Some((start, end, property)) if !(start <= pos && pos < end) => {
                match find_automatic_composition_in_buffer(ctx, pass.as_deref_mut(), pos, to) {
                    Some((s, e, gstring)) if (if e <= pos { e > end } else { s < start }) => {
                        Some(LocatedComposition::Automatic {
                            start: s,
                            end: e,
                            gstring,
                        })
                    }
                    _ => Some(LocatedComposition::Stored {
                        start,
                        end,
                        property,
                    }),
                }
            }
            found => {
                found.map(|(start, end, property)| LocatedComposition::Stored {
                    start,
                    end,
                    property,
                })
            }
            .or_else(|| {
                find_automatic_composition_in_buffer(ctx, pass.as_deref_mut(), pos, to).map(
                    |(s, e, gstring)| LocatedComposition::Automatic {
                        start: s,
                        end: e,
                        gstring,
                    },
                )
            }),
        }
    };

    let Some(found) = found else {
        return Ok(Value::NIL);
    };
    let (start, end, prop) = match found {
        LocatedComposition::Automatic {
            start,
            end,
            gstring,
        } => {
            return Ok(Value::list(vec![
                Value::fixnum(start),
                Value::fixnum(end),
                gstring,
            ]));
        }
        LocatedComposition::Stored {
            start,
            end,
            property,
        } => (start, end, property),
    };

    if !composition_valid_unregistered(start, end, prop) {
        return Ok(Value::list(vec![
            Value::fixnum(start),
            Value::fixnum(end),
            Value::NIL,
        ]));
    }
    if !detail {
        return Ok(Value::list(vec![
            Value::fixnum(start),
            Value::fixnum(end),
            Value::T,
        ]));
    }

    // Requesting detail runs GNU `get_composition_id` (the detail branch of
    // `Ffind_composition_internal`), which registers the composition (rewriting
    // the property to Form-B) — unless the composition is invalid, in which case
    // it returns -1 and the property is left untouched.
    let (length, components, mod_func, registered) =
        composition_parts_any(prop).expect("valid composition decodes");
    let width_env =
        crate::encoding::CharacterWidthPolicy::from_context(ctx).composition_width_env();
    let (key, relative_p, width) = if let Some(id) = registered {
        // Already Form-B: return cached `composition_table[id]` metadata.
        let (relative_p, width) = composition_lookup_entry(id).map_or_else(
            || {
                let rel = composition_lookup_relative(id);
                let w = if rel {
                    composition_relative_width(&components, width_env)
                } else {
                    composition_rule_based_width(&components, width_env)
                };
                (rel, w)
            },
            |entry| (entry.relative_p, entry.width),
        );
        (components, relative_p, width)
    } else {
        let relative_p = composition_relative_p(components);
        let key = composition_components_key(
            ctx.buffers().current_buffer(),
            components,
            args[2],
            start,
            None,
            end - start,
        );
        // GNU `get_composition_id` validates the components and returns -1 for an
        // invalid composition (e.g. an even-length rule vector). On -1 the detail
        // `tail` is nil, so only `(FROM TO)` is returned and PROP is not
        // registered.
        let Some(initial_width) = composition_get_id_width(components, &key, width_env) else {
            return Ok(Value::list(vec![Value::fixnum(start), Value::fixnum(end)]));
        };
        let (_, entry) =
            composition_register_prop(prop, key, length, mod_func, relative_p, initial_width);
        (key, entry.relative_p, entry.width)
    };
    Ok(Value::list(vec![
        Value::fixnum(start),
        Value::fixnum(end),
        key,
        if relative_p { Value::T } else { Value::NIL },
        mod_func,
        Value::fixnum(width),
    ]))
}

/// Stack-inline character-code buffer for `composition-get-gstring` (avoids
/// heap allocation for all compositions up to 16 characters).
enum GstringCodeBuf {
    Inline { len: usize, buf: [u32; 16] },
    Heap(Vec<u32>),
}

impl GstringCodeBuf {
    fn new() -> Self {
        Self::Inline {
            len: 0,
            buf: [0; 16],
        }
    }

    #[inline]
    fn push(&mut self, code: u32) {
        match self {
            Self::Inline { len, buf } => {
                if *len < buf.len() {
                    buf[*len] = code;
                    *len += 1;
                } else {
                    let mut heap = Vec::with_capacity(buf.len() * 2);
                    heap.extend_from_slice(buf);
                    heap.push(code);
                    *self = Self::Heap(heap);
                }
            }
            Self::Heap(vec) => vec.push(code),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::Inline { len, buf } => &buf[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }
}

#[inline]
fn utf8_unix_coding_symbol() -> Value {
    static SYM: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    Value::from_sym_id(*SYM.get_or_init(|| neovm_value::intern::intern("utf-8-unix")))
}

#[inline]
fn gstring_header_head(font_object: Value) -> Value {
    if font_object.is_font_object() {
        font_object
    } else {
        utf8_unix_coding_symbol()
    }
}

fn extract_gstring_codes<H: TextHost>(
    ctx: &H,
    from_val: Value,
    to_val: Value,
    string: Value,
) -> Result<GstringCodeBuf, Flow> {
    let mut codes = GstringCodeBuf::new();
    if string.is_nil() {
        let byte_range =
            neovm_edit::emacs_core::editfns::current_buffer_accessible_char_region_in_buffers(
                ctx.buffers(),
                &from_val,
                &to_val,
            )?;
        let Some(buf) = ctx.buffers().current_buffer() else {
            return Err(signal("error", vec![Value::string("No current buffer")]));
        };
        if !buf.get_multibyte() {
            return Err(signal(
                "error",
                vec![Value::string("Attempt to shape unibyte text")],
            ));
        }
        let Some(byte_range) = byte_range else {
            return Err(signal("error", vec![Value::string("No current buffer")]));
        };
        let mut cursor = byte_range.start();
        let end_byte = byte_range.end();
        while cursor < end_byte {
            let Some(code) = buf.char_after_emacs_byte_pos(cursor).map(EmacsChar::code) else {
                break;
            };
            codes.push(code);
            let Some(len) = buf.char_after_emacs_byte_len(cursor) else {
                break;
            };
            cursor = cursor.add_len(len);
        }
    } else {
        let text = expect_string_value(&string)?;
        if !text.is_multibyte() && text.as_bytes().iter().any(|byte| *byte >= 0x80) {
            return Err(signal(
                "error",
                vec![Value::string("Attempt to shape unibyte text")],
            ));
        }
        let char_len = text.schars() as i64;
        let (from, to) = validate_subarray_indices(string, from_val, to_val, char_len)?;
        let from = from as usize;
        let to = to as usize;
        let bytes = text.as_bytes();
        if !text.is_multibyte() || text.schars() == text.sbytes() {
            for &b in &bytes[from..to] {
                codes.push(u32::from(b));
            }
        } else {
            let mut pos = 0usize;
            for idx in 0..to {
                let tail = bytes.get(pos..).unwrap_or_default();
                let (cp, len) = neovm_value::heap_types::decode_declared_multibyte_char(tail);
                if idx >= from {
                    codes.push(cp.code());
                }
                pos += len;
            }
        }
    }
    if codes.is_empty() {
        return Err(signal(
            "error",
            vec![Value::string("Attempt to shape zero-length text")],
        ));
    }
    Ok(codes)
}

/// `(composition-get-gstring FROM TO FONT-OBJECT STRING)`
///
/// Return a gstring (grapheme cluster string) for composing characters
/// between FROM and TO with FONT-OBJECT in STRING (GNU `Fcomposition_get_gstring`,
/// `src/composite.c:1936-1996`).
#[doc(hidden)]
pub fn composition_get_gstring<H: TextHost>(ctx: &mut H, args: &[Value]) -> EvalResult {
    expect_args("composition-get-gstring", args, 4)?;

    let font_object = args[2];
    // GNU `Fcomposition_get_gstring` (`src/composite.c:1942-1951`) validates
    // a non-font-object designator via `decode_live_terminal` BEFORE reading
    // FROM/TO/STRING.
    if !font_object.is_font_object() {
        ctx.validate_composition_terminal(font_object)?;
    }

    let codes = extract_gstring_codes(ctx, args[0], args[1], args[3])?;
    let segment = codes.as_slice();
    let header_head = gstring_header_head(font_object);

    // GNU `Fcomposition_get_gstring` consults `gstring_hash_table` by the
    // header before building the body (src/composite.c:1981-1988).  A hit is
    // the previously SHAPED gstring with its ID set; returning it lets the
    // automatic-composition search skip the rule call entirely on re-display.
    // Probe by `(header_head, segment)` directly so cache hits avoid
    // allocating or overwriting a Lisp header vector.
    if let Some(cached) = ctx.composition_gstring_cache_lookup_header_codes(header_head, segment) {
        return Ok(cached);
    }

    // Reuse GNU's `gstring_work` / `gstring_work_headers` scratch vectors and
    // mutate existing 10-slot glyph vectors in place (`src/composite.c:867-918,
    // 1990-1995`), preserving GNU's `eq` reuse and zero-GC behavior for
    // repeated uncached compositions.
    let gstring = ctx.acquire_gstring_scratch(header_head, segment);
    let width_table = if font_object.is_font_object() {
        None
    } else {
        crate::encoding::char_width_table_value(ctx)
    };
    for (i, &raw_code) in segment.iter().enumerate() {
        let code = i64::from(raw_code);
        let index = Value::fixnum(i as i64);
        let (code_slot, width, lbearing, rbearing, ascent, descent) =
            if font_object.is_font_object() {
                match ctx.font_glyph_text_metrics(font_object, raw_code) {
                    Some(metrics) => (
                        Value::fixnum(i64::from(metrics.code)),
                        metrics.width,
                        metrics.lbearing,
                        metrics.rbearing,
                        metrics.ascent,
                        metrics.descent,
                    ),
                    None => {
                        let width = crate::encoding::char_width_in_table(width_table, raw_code);
                        (Value::fixnum(code), width as i64, 0, width as i64, 1, 0)
                    }
                }
            } else {
                let width = crate::encoding::char_width_in_table(width_table, raw_code);
                (Value::fixnum(code), width as i64, 0, width as i64, 1, 0)
            };
        let existing_glyph = gstring
            .as_vector_data()
            .and_then(|slots| slots.get(2 + i))
            .filter(|glyph| glyph.as_vector_data().is_some_and(|v| v.len() == 10));
        if let Some(glyph) = existing_glyph {
            glyph.set_vector_slot(0, index);
            glyph.set_vector_slot(1, index);
            glyph.set_vector_slot(2, Value::fixnum(code));
            glyph.set_vector_slot(3, code_slot);
            glyph.set_vector_slot(4, Value::fixnum(width));
            glyph.set_vector_slot(5, Value::fixnum(lbearing));
            glyph.set_vector_slot(6, Value::fixnum(rbearing));
            glyph.set_vector_slot(7, Value::fixnum(ascent));
            glyph.set_vector_slot(8, Value::fixnum(descent));
            glyph.set_vector_slot(9, Value::NIL);
        } else {
            let glyph = Value::vector(vec![
                index,
                index,
                Value::fixnum(code),
                code_slot,
                Value::fixnum(width),
                Value::fixnum(lbearing),
                Value::fixnum(rbearing),
                Value::fixnum(ascent),
                Value::fixnum(descent),
                Value::NIL,
            ]);
            gstring.set_vector_slot(2 + i, glyph);
        }
    }
    let total_len = gstring.as_vector_data().map_or(0, |slots| slots.len());
    for slot_idx in (2 + segment.len())..total_len {
        gstring.set_vector_slot(slot_idx, Value::NIL);
    }

    Ok(gstring)
}

/// GNU `composition_gstring_p`: validate the public glyph-string shape before
/// a font driver sees it.  A glyph vector after the first nil slot is unused,
/// exactly as in `src/composite.c`.
#[doc(hidden)]
pub fn composition_gstring_p<H: TextHost>(ctx: &H, value: Value) -> bool {
    let symbol_mode = ctx.symbol_mode();
    let Some(gstring) = value.as_vector_data() else {
        return false;
    };
    if gstring.len() < 2 {
        return false;
    }
    let header_value = gstring.at(0);
    let Some(header) = header_value.as_vector_data() else {
        return false;
    };
    if header.len() < 2 {
        return false;
    }
    let header_font = header.at(0);
    let valid_header_font = header_font.is_nil()
        || header_font.is_font_object()
        || header_font
            .as_symbol_name(symbol_mode)
            .is_some_and(|name| ctx.coding_systems().is_known_or_derived(name));
    if !valid_header_font
        || !header[1..]
            .iter()
            .all(|value| value.as_int().is_some_and(|code| code >= 0))
    {
        return false;
    }
    let gstring_id = gstring.at(1);
    if !(gstring_id.is_nil() || gstring_id.as_int().is_some_and(|id| id >= 0)) {
        return false;
    }
    gstring[2..]
        .iter()
        .take_while(|glyph| !glyph.is_nil())
        .all(|glyph| {
            glyph
                .as_vector_data()
                .is_some_and(|slots| slots.len() == 10)
        })
}

/// `(clear-composition-cache)`
///
/// Clear the internal composition cache.
///
/// Stub: no cache to clear, return nil.
#[cfg(test)]
pub(crate) fn clear_composition_cache(args: &[Value]) -> EvalResult {
    expect_max_args("clear-composition-cache", &args, 0)?;
    Ok(Value::NIL)
}

/// `(composition-sort-rules RULES)`
///
/// Sort composition rules by priority.
///
/// Batch-compatible subset:
/// - nil RULES => nil
/// - non-list RULES => `(wrong-type-argument listp RULES)`
/// - list entries that are not composition rules => generic invalid-rule error
/// - otherwise return RULES unchanged
pub(crate) fn composition_sort_rules(args: &[Value]) -> EvalResult {
    expect_args("composition-sort-rules", &args, 1)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }

    let items = list_to_vec(&args[0]).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), args[0]],
        )
    })?;

    for item in items {
        if !item.is_cons() {
            return Err(signal(
                "error",
                vec![Value::string("Invalid composition rule in RULES argument")],
            ));
        }
    }

    Ok(args[0])
}

#[doc(hidden)]
pub fn compose_string<H: crate::emacs_core::text_host::TextHost>(
    _ctx: &mut H,
    args: &[Value],
) -> EvalResult {
    compose_string_internal(args)
}

#[doc(hidden)]
pub fn clear_cache<H: crate::emacs_core::text_host::TextHost>(
    ctx: &mut H,
    args: &[Value],
) -> EvalResult {
    expect_max_args("clear-composition-cache", &args, 0)?;
    ctx.composition_gstring_cache_clear()
}

#[doc(hidden)]
pub fn sort_rules<H: crate::emacs_core::text_host::TextHost>(
    _ctx: &mut H,
    args: &[Value],
) -> EvalResult {
    composition_sort_rules(args)
}

// ---------------------------------------------------------------------------
// Bootstrap variables
// ---------------------------------------------------------------------------

pub fn register_bootstrap_vars(obarray: &mut neovm_value::symbol::Obarray) {
    // Official Emacs leaves unicode-category-table as nil at C init time;
    // it is populated later by characters.el via unicode-property-table-internal.
    // character.c:1156 DEFVAR_LISP, init nil.
    obarray.define_special_variable("unicode-category-table", Value::NIL);
    // `char-unify-table` is deliberately NOT seeded.  GNU creates it lazily --
    // `define_charset` (charset.c:1364) is what gives the symbol a value, and
    // `(boundp 'char-unify-table)` is nil until then, so a nil seed here would
    // make the name bound where GNU's is not.  The unified-char table this port
    // uses internally is Rust-side storage, not this symbol; nothing reads it.
    // composition-function-table must be a real char-table (composite.c:2289).
    obarray.seed_value(
        "composition-function-table",
        make_char_table_value(Value::NIL, Value::NIL),
    );
    // composite.c:2231 DEFVAR_LISP, init Qt.
    obarray.define_special_variable("auto-composition-mode", Value::T);
    // composite.c:2215 DEFVAR_LISP,
    // `Vcompose_chars_after_function = intern_c_string ("compose-chars-after")'.
    // The initializer is the SYMBOL, not a function object: `Fcompose_region'
    // funcalls whatever the variable names, and `lisp/composite.el:212' defines
    // `compose-chars-after' itself.  Seeding nil here would have been a
    // different default from GNU's, not a milder one.
    obarray.define_special_variable(
        "compose-chars-after-function",
        Value::symbol("compose-chars-after"),
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
/// Round 3w (plan-3w.md section 7, C1): this World state lives in a
/// thread-local while its World's Baton holder runs, and in the World while
/// it is parked. The Green runtime takes it at a park and restores it at the
/// next resume, so every Lisp thread sees one value, as in GNU. (N-mutator
/// mode needs shared storage instead: a recorded obligation.)
#[cold]
#[doc(hidden)]
pub fn world_state_placeholder() -> Box<dyn std::any::Any> {
    Box::new(CompositionRegistry {
        next_id: 0,
        dedup: std::collections::HashMap::new(),
        entries: Vec::new(),
    })
}

#[cold]
#[doc(hidden)]
pub fn swap_world_state(slot: &mut dyn std::any::Any) {
    let slot = slot
        .downcast_mut::<CompositionRegistry>()
        .expect("carried World state");
    COMPOSITION_REGISTRY.with(|registry| std::mem::swap(&mut *registry.borrow_mut(), slot));
}

#[cfg(test)]
#[path = "tests/composite_test.rs"]
mod tests;
