//! Text property and overlay builtins for the Elisp interpreter.
//!
//! Bridges the buffer's `TextPropertyTable` and `OverlayList` to Elisp
//! functions like `put-text-property`, `make-overlay`, etc.

use crate::emacs_core::edit_host::{EditHost, EditVariableRead};
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_max_args, expect_min_args};
use neovm_value::intern::{NIL_SYM_ID, T_SYM_ID};
use neovm_value::symbol::CanonicalAccess;
// storage imports removed — now using emacs_char directly
use neovm_value::symbol::Obarray;

// GNU's fixed `Qfontified`: every fontification scan probes this property.
static FONTIFIED_PROPERTY: WellKnown = WellKnown::Fontified;
#[doc(hidden)]
pub use crate::buffer::text_props::{PropertyPlistApplication, TextPropertyTable};
use crate::buffer::{
    Buffer, BufferId, BufferManager, CharLen, CharPos0, CharRange, EmacsBytePos, EmacsByteRange,
    LispCharPos1,
};
use crate::emacs_core::display_metrics::WindowId;
use neovm_value::intern::SymId;
use neovm_value::intern::WellKnown;
use neovm_value::tagged::value::SymbolMode;
use neovm_value::value::text_props::BorrowedIntervalPlist;
use neovm_value::value::*;
use std::collections::{HashMap, HashSet};
use strum::IntoStaticStr;

mod raw_plist_lookup;

/// Lisp variables that control native text-property resolution.
///
/// GNU keeps these in predeclared `V...`/`Q...` globals.  A closed Rust enum
/// gives the corresponding Neomacs variables stable identities too: callers
/// cannot accidentally put a string-based lookup back on a per-character or
/// per-insertion path, and adding a modeled variable requires an explicit
/// cache slot in the exhaustive match below.
#[derive(Clone, Copy, Debug, Eq, PartialEq, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum TextPropertyControlVariable {
    CharPropertyAliasAlist,
    DefaultTextProperties,
    InhibitPointMotionHooks,
    SymbolsWithPosEnabled,
    TextPropertyDefaultNonsticky,
}

impl TextPropertyControlVariable {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn name(self) -> &'static str {
        self.into()
    }

    pub(crate) fn symbol_id(self) -> SymId {
        use std::sync::OnceLock;

        static CHAR_PROPERTY_ALIAS_ALIST: OnceLock<SymId> = OnceLock::new();
        static DEFAULT_TEXT_PROPERTIES: OnceLock<SymId> = OnceLock::new();
        static INHIBIT_POINT_MOTION_HOOKS: OnceLock<SymId> = OnceLock::new();
        static SYMBOLS_WITH_POS_ENABLED: OnceLock<SymId> = OnceLock::new();
        static TEXT_PROPERTY_DEFAULT_NONSTICKY: OnceLock<SymId> = OnceLock::new();

        match self {
            Self::CharPropertyAliasAlist => {
                *CHAR_PROPERTY_ALIAS_ALIST.get_or_init(|| neovm_value::intern::intern(self.into()))
            }
            Self::DefaultTextProperties => {
                *DEFAULT_TEXT_PROPERTIES.get_or_init(|| neovm_value::intern::intern(self.into()))
            }
            Self::InhibitPointMotionHooks => {
                *INHIBIT_POINT_MOTION_HOOKS.get_or_init(|| neovm_value::intern::intern(self.into()))
            }
            Self::SymbolsWithPosEnabled => {
                *SYMBOLS_WITH_POS_ENABLED.get_or_init(|| neovm_value::intern::intern(self.into()))
            }
            Self::TextPropertyDefaultNonsticky => *TEXT_PROPERTY_DEFAULT_NONSTICKY
                .get_or_init(|| neovm_value::intern::intern(self.into())),
        }
    }

    /// Read this variable for one explicit buffer, falling back to its global
    /// default exactly as GNU's buffer-local value machinery does.
    pub(crate) fn value_for_buffer<'a, Vars: EditVariableRead<'a>>(
        self,
        vars: Vars,
        buf: &Buffer,
    ) -> Option<Value> {
        vars.value_in_buffer(Some(buf), self.symbol_id())
    }
}

/// The two properties that override default text-property stickiness.
///
/// GNU's interval code compares `Qfront_sticky` and `Qrear_nonsticky`
/// directly.  Carrying the distinction as an enum prevents arbitrary strings
/// from entering the insertion merge and makes every property-to-symbol
/// mapping exhaustive.
#[derive(Clone, Copy, Debug, Eq, PartialEq, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
#[doc(hidden)]
pub enum StickinessProperty {
    FrontSticky,
    RearNonsticky,
}

impl StickinessProperty {
    pub(crate) fn symbol_id(self) -> SymId {
        use std::sync::OnceLock;

        static FRONT_STICKY: OnceLock<SymId> = OnceLock::new();
        static REAR_NONSTICKY: OnceLock<SymId> = OnceLock::new();

        match self {
            Self::FrontSticky => {
                *FRONT_STICKY.get_or_init(|| neovm_value::intern::intern(self.into()))
            }
            Self::RearNonsticky => {
                *REAR_NONSTICKY.get_or_init(|| neovm_value::intern::intern(self.into()))
            }
        }
    }

    #[doc(hidden)]
    pub fn value(self) -> Value {
        Value::from_sym_id(self.symbol_id())
    }
}

#[doc(hidden)]
pub fn init_textprop_vars(obarray: &mut neovm_value::symbol::Obarray) {
    let default_properties = TextPropertyControlVariable::DefaultTextProperties;
    obarray.seed_value(default_properties.name(), Value::NIL);
    obarray.make_special(default_properties.name());

    let alias_alist = TextPropertyControlVariable::CharPropertyAliasAlist;
    obarray.seed_value(alias_alist.name(), Value::NIL);
    obarray.make_special(alias_alist.name());

    obarray.seed_value(
        TextPropertyControlVariable::InhibitPointMotionHooks.name(),
        Value::T,
    );
    obarray.make_special("inhibit-point-motion-hooks");

    let default_nonsticky = TextPropertyControlVariable::TextPropertyDefaultNonsticky;
    let default_nonsticky_name = default_nonsticky.name();
    obarray.seed_value(
        default_nonsticky_name,
        default_text_property_nonsticky_alist(),
    );
    obarray.make_special(default_nonsticky_name);
    // Mirrors GNU `Fmake_variable_buffer_local` (`data.c:2142-2207`):
    // flip the redirect tag to LOCALIZED, allocate a BLV, set
    // local_if_set = 1. Replaces the legacy `make_buffer_local`
    // helper which was destructive (set the redirect back to
    // PLAINVAL and orphaned the BLV).
    {
        let id = default_nonsticky.symbol_id();
        let default = obarray
            .canonical_find_value(CanonicalAccess::BOOTSTRAP, id)
            .unwrap_or(neovm_value::value::Value::NIL);
        obarray.make_symbol_localized(id, default);
        obarray.set_blv_local_if_set(id, true);
    }
}

// ---------------------------------------------------------------------------
// Helpers (local to this module)
// ---------------------------------------------------------------------------

#[inline]
fn buffer_char_to_emacs_byte_pos(buf: &Buffer, char_pos: CharPos0) -> EmacsBytePos {
    buf.char_pos_to_emacs_byte_pos_clamped(char_pos)
}

#[inline]
fn buffer_char_to_byte_pos(buf: &Buffer, char_pos: CharPos0) -> usize {
    buffer_char_to_emacs_byte_pos(buf, char_pos).get()
}

#[inline]
fn buffer_end_emacs_byte_pos(buf: &Buffer) -> EmacsBytePos {
    buf.total_emacs_byte_end_pos()
}

#[inline]
fn string_char_pos(pos: usize) -> CharPos0 {
    CharPos0::new(pos)
}

#[inline]
fn string_char_len(len: usize) -> CharLen {
    CharLen::new(len)
}

fn expect_int_in_buffers(buffers: &BufferManager, value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _ if super::marker::is_marker(value) => {
            super::marker::marker_position_as_int_with_buffers(buffers, value)
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        )),
    }
}

fn expect_integer_or_marker(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _ if super::marker::is_marker(value) => super::marker::marker_position_as_int(value),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), *value],
        )),
    }
}

#[doc(hidden)]
pub fn expect_integer_or_marker_in_buffers(
    buffers: &BufferManager,
    value: &Value,
) -> Result<i64, Flow> {
    super::position::fix_position_with_buffers(buffers, value)
}

/// Text property keys are Lisp objects and are compared by identity, matching
/// GNU Emacs interval plists.
pub(crate) fn expect_property_key(value: &Value) -> Result<Value, Flow> {
    Ok(*value)
}

pub fn register_bootstrap_vars(obarray: &mut neovm_value::symbol::Obarray) {
    obarray.seed_value(
        TextPropertyControlVariable::DefaultTextProperties.name(),
        Value::NIL,
    );
    obarray.seed_value(
        TextPropertyControlVariable::CharPropertyAliasAlist.name(),
        Value::NIL,
    );
    obarray.seed_value(
        TextPropertyControlVariable::InhibitPointMotionHooks.name(),
        Value::T,
    );
    obarray.seed_value(
        TextPropertyControlVariable::TextPropertyDefaultNonsticky.name(),
        default_text_property_nonsticky_alist(),
    );
}

/// GNU's effective default for `text-property-default-nonsticky', which is
/// assembled in TWO C files and is therefore not what either one alone says:
/// `syms_of_textprop' seeds the alist with syntax-table and display
/// (src/textprop.c:2426-2429), and `syms_of_composite' conses `composition'
/// onto the FRONT of whatever is already there (src/composite.c:2212-2213).
///
/// This lives in one function because the value used to be spelled out at four
/// separate installation sites, so correcting one of them was silently undone
/// by the next one to run.
#[doc(hidden)]
pub fn default_text_property_nonsticky_alist() -> Value {
    Value::list(vec![
        Value::cons(Value::symbol("composition"), Value::T),
        Value::cons(Value::symbol("syntax-table"), Value::T),
        Value::cons(Value::symbol("display"), Value::T),
    ])
}

fn current_textprop_variable_value<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    variable: TextPropertyControlVariable,
) -> Option<Value> {
    textprop_variable_value_for_buffer(vars, buffers.current_buffer(), variable)
}

/// Cached interned symbols for point-motion property checks (`intangible`,
/// `point-left`, `point-entered`, `category`). Storing `SymId` keeps the static
/// `Sync` while avoiding string hashing on every motion primitive.
pub(crate) struct PointMotionPropertySymbols {
    intangible: SymId,
    point_left: SymId,
    point_entered: SymId,
    category: SymId,
}

impl PointMotionPropertySymbols {
    #[inline(always)]
    pub(crate) fn intangible(&self) -> Value {
        Value::from_sym_id(self.intangible)
    }

    #[inline(always)]
    pub(crate) fn point_left(&self) -> Value {
        Value::from_sym_id(self.point_left)
    }

    #[inline(always)]
    pub(crate) fn point_entered(&self) -> Value {
        Value::from_sym_id(self.point_entered)
    }

    #[inline(always)]
    pub(crate) fn category(&self) -> Value {
        Value::from_sym_id(self.category)
    }

    #[inline(always)]
    pub(crate) fn text_props(&self) -> [Value; 4] {
        [
            self.intangible(),
            self.point_left(),
            self.point_entered(),
            self.category(),
        ]
    }
}

#[inline(always)]
pub(crate) fn point_motion_property_symbols() -> &'static PointMotionPropertySymbols {
    static SYMS: std::sync::OnceLock<PointMotionPropertySymbols> = std::sync::OnceLock::new();
    SYMS.get_or_init(|| PointMotionPropertySymbols {
        intangible: neovm_value::intern::intern("intangible"),
        point_left: neovm_value::intern::intern("point-left"),
        point_entered: neovm_value::intern::intern("point-entered"),
        category: neovm_value::intern::intern("category"),
    })
}

/// Returns `true` when neither `intangible` adjustment nor
/// `point-left`/`point-entered` hooks can fire in `buf`:
///
/// 1. The buffer has neither a text-property tree nor any overlays; or
/// 2. `inhibit-point-motion-hooks` is truthy in `buf` (single obarray lookup
///    for the common plain global); or
/// 3. Neither `buf`'s text-property table nor its overlay summary can contain
///    `intangible`, `point-left`, `point-entered`, or `category`, and both
///    `char-property-alias-alist` and `default-text-properties` are nil.
#[inline]
pub(crate) fn buffer_point_motion_hooks_skipped<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buf: &Buffer,
) -> bool {
    if !buf.text_props_tree_present() && buf.overlays().is_empty() {
        return true;
    }
    if textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::InhibitPointMotionHooks,
    )
    .is_some_and(Value::is_truthy)
    {
        return true;
    }
    let syms = point_motion_property_symbols();
    let text_props = syms.text_props();
    if !buf.text_props_property_names_are_absent(&text_props) {
        return false;
    }
    let overlays = buf.overlays();
    if !overlays.is_empty()
        && (overlays.may_contain_property(syms.intangible())
            || overlays.may_contain_property(syms.category()))
    {
        return false;
    }
    if textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::CharPropertyAliasAlist,
    )
    .is_some_and(|v| v.is_cons())
    {
        return false;
    }
    if textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::DefaultTextProperties,
    )
    .is_some_and(|v| v.is_cons())
    {
        return false;
    }
    true
}

/// Whether `buf` has no overlays, no `char-property-alias-alist`, and no
/// `default-text-properties`, so all display-stop properties (`invisible`,
/// `display`, `composition`) can be answered by a single text-property interval
/// descent without consulting overlays or global property defaults.
#[doc(hidden)]
pub fn buffer_has_direct_display_stop_path<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buf: &Buffer,
) -> bool {
    if !buf.overlays().is_empty() {
        return false;
    }
    if textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::SymbolsWithPosEnabled,
    )
    .is_some_and(Value::is_truthy)
    {
        return false;
    }
    if textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::CharPropertyAliasAlist,
    )
    .is_some_and(|v| v.is_cons())
    {
        return false;
    }
    if textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::DefaultTextProperties,
    )
    .is_some_and(|v| v.is_cons())
    {
        return false;
    }
    true
}

/// Whether `default-text-properties` is nil (or unbound) in `buf`.
///
/// Used by display/motion fast paths to prove that an overlay-free buffer with
/// an empty text-property table cannot produce any `invisible`, `display`, or
/// `composition` properties at any position.
#[doc(hidden)]
pub fn buffer_default_text_properties_is_nil<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buf: &Buffer,
) -> bool {
    textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::DefaultTextProperties,
    )
    .is_none_or(|defaults| !defaults.is_cons())
}

/// Whether `buf` can resolve `prop` directly from its text-property intervals
/// without consulting overlays, `char-property-alias-alist`, or
/// `default-text-properties`.
///
/// Mirrors the preconditions under which GNU `Fget_char_property` /
/// `TEXT_PROP_MEANS_INVISIBLE` reduce to a pure interval-tree read (still
/// resolving a per-interval `category` symbol when present).
#[doc(hidden)]
pub fn buffer_has_direct_char_property_path<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buf: &Buffer,
    _prop: Value,
) -> bool {
    if !buf.overlays().is_empty() {
        return false;
    }
    if textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::SymbolsWithPosEnabled,
    )
    .is_some_and(Value::is_truthy)
    {
        return false;
    }
    if textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::CharPropertyAliasAlist,
    )
    .is_some_and(|v| v.is_cons())
    {
        return false;
    }
    if textprop_variable_value_for_buffer(
        vars,
        Some(buf),
        TextPropertyControlVariable::DefaultTextProperties,
    )
    .is_some_and(|defaults| defaults.is_cons())
    {
        return false;
    }
    true
}

fn textprop_variable_value_for_buffer<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    target_buf: Option<&crate::buffer::buffer::Buffer>,
    variable: TextPropertyControlVariable,
) -> Option<Value> {
    let obarray = vars.obarray();
    // Text-property control vars (char-property-alias-alist, default-text-
    // properties, inhibit-*, ...) are almost always plain globals. A global
    // (non-Localized) symbol can never be in a buffer's local_var_alist, so
    // skip the per-buffer scan for it -- this runs during redisplay and was
    // ~3% of the layout profile. See `Obarray::is_localized`. The caller
    // passes a closed typed identity so the hot path cannot re-intern a name.
    let sym_id = variable.symbol_id();
    // One obarray lookup, then the symbol's own redirect: a plain global
    // answers from its cell; a localized one (font-lock makes
    // `char-property-alias-alist` buffer-local) is read through the BLV's
    // where-buffer cache (GNU's swapped-in cell: an epoch compare, an id
    // compare and a cons cdr on a hit), which answers with the buffer's
    // binding or the default. These reads run up to three times per
    // char-property lookup; asking `is_localized` first and then reading
    // looked the symbol up twice. Anything else (a forwarder, an alias)
    // takes the general reader.
    let Some(sym) = obarray.get_by_id(sym_id) else {
        return None;
    };
    match sym.value_cell() {
        neovm_value::symbol::ValueCell::Plain(value) if !value.is_unbound() => {
            return Some(value);
        }
        neovm_value::symbol::ValueCell::Plain(_) => {}
        neovm_value::symbol::ValueCell::Localized(_) => {
            if let Some(buf) = target_buf
                && let Some(value) = obarray.read_localized_symbol_for_buffer(
                    sym_id,
                    sym,
                    buf.id,
                    buf.local_var_alist_value(),
                )
            {
                return (!value.is_unbound()).then_some(value);
            }
        }
        // `default-text-properties` is a C-defined global: its forwarder is
        // the value, read exactly as `symbol_value_id_copied` reads it,
        // without looking the symbol up a second time.
        neovm_value::symbol::ValueCell::Forwarded(fwd) => {
            return fwd.load();
        }
        neovm_value::symbol::ValueCell::Alias(_) => {}
    }
    vars.value_in_buffer(target_buf, sym_id)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn plist_get_value(plist: Value, prop: Value) -> Option<Value> {
    raw_plist_lookup::get(plist, prop)
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn plist_slice_get_value(plist: &[(Value, Value)], prop: Value) -> Option<Value> {
    plist
        .iter()
        .find_map(|(key, value)| eq_value(key, &prop).then_some(*value))
}

/// Iterate cons cells of a `char-property-alias-alist` entry tail with Floyd's
/// tortoise-and-hare cycle guard so a circular alias tail always terminates.
#[inline]
fn cycle_safe_alias_iter(mut aliases: Value) -> impl Iterator<Item = Value> {
    let mut slow = aliases;
    let mut step = false;
    std::iter::from_fn(move || {
        if !aliases.is_cons() {
            return None;
        }
        let alias = aliases.cons_car();
        aliases = aliases.cons_cdr();
        if step {
            slow = slow.cons_cdr();
            if slow.bits() == aliases.bits() {
                aliases = Value::NIL;
            }
        }
        step = !step;
        Some(alias)
    })
}

fn assq_rest(list: Value, prop: Value) -> Option<Value> {
    for entry in cycle_safe_alias_iter(list) {
        if entry.is_cons() && eq_value(&entry.cons_car(), &prop) {
            return Some(entry.cons_cdr());
        }
    }
    None
}

fn symbol_id_for_property_lookup(value: Value) -> Option<SymId> {
    match value.kind() {
        ValueKind::Nil => Some(NIL_SYM_ID),
        ValueKind::T => Some(T_SYM_ID),
        ValueKind::Symbol(id) => Some(id),
        _ => None,
    }
}

/// What one property list says directly about a property: its own value, and
/// the `category` symbol that may supply one on its behalf.
///
/// GNU's `lookup_char_property` reads both in a SINGLE pass over the plist
/// (`src/intervals.c`), and so must we: this runs on the syntax scanner's
/// run-refill path, where a second pass over a font-lock plist to ask "is there
/// a category here?" measured ~1.6% of a syntax-scan profile.
#[derive(Clone, Copy, Default)]
pub struct DirectCharProperties {
    /// The property's own entry. `Some(nil)` means present with value nil,
    /// which GNU honours over every fallback.
    pub value: Option<Value>,
    /// The `category` entry's value, whatever its type.
    pub category: Option<Value>,
}

impl DirectCharProperties {
    /// Read both entries through a caller's property getter, for sources that
    /// are not a walkable plist (overlays, layout buffer views). Two probes,
    /// where [`Self::from_plist`] needs one pass; none of these callers is on
    /// the per-character scanning path.
    pub fn from_getter<F>(mut get: F, prop: Value) -> Self
    where
        F: FnMut(Value) -> Option<Value>,
    {
        let value = get(prop);
        let category = value
            .is_none()
            .then(|| get(Value::from_sym_id(category_sym_id())))
            .flatten();
        Self { value, category }
    }

    /// Scan a Lisp plist once for `prop` and for `category`, as GNU's
    /// `lookup_char_property` loop does.
    #[inline]
    pub fn from_plist(plist: Value, prop: Value) -> Self {
        let category_key = Value::from_sym_id(category_sym_id());
        let mut found = Self::default();
        let mut tail = plist;
        while tail.is_cons() {
            let key = tail.cons_car();
            let rest = tail.cons_cdr();
            if !rest.is_cons() {
                break;
            }
            if eq_value(&key, &prop) {
                // GNU returns here: the direct entry wins outright, and a
                // later `category` cannot be consulted.
                found.value = Some(rest.cons_car());
                return found;
            }
            if eq_value(&key, &category_key) {
                found.category = Some(rest.cons_car());
            }
            tail = rest.cons_cdr();
        }
        found
    }

    #[inline]
    fn from_borrowed_plist(plist: BorrowedIntervalPlist<'_>, prop: Value) -> Self {
        let (value, category) =
            plist.get_eq_with_fallback(prop, Value::from_sym_id(category_sym_id()));
        Self { value, category }
    }
}

/// Resolve one GNU effective character property from what its property list
/// says directly.
///
/// This is the shared implementation of `lookup_char_property' precedence
/// from GNU `src/intervals.c`: a directly present canonical property wins even
/// when its value is nil; otherwise a non-nil category property wins; then
/// non-nil aliases are considered in order; finally the caller-supplied
/// optional `default-text-properties' value is used for text properties.
/// Overlay callers supply no default. Callers own the environment adapters
/// because evaluator lookups and immutable layout snapshots obtain
/// category/default values differently, and because only a caller holding a
/// real plist can read `direct` in one pass.
///
/// `alias_get` is consulted only for a non-empty `aliases` list, which
/// `char-property-alias-alist` leaves empty in every default configuration.
#[inline]
pub fn resolve_effective_char_property<C, A, G>(
    direct: DirectCharProperties,
    mut category_get: C,
    prop: Value,
    aliases: A,
    mut alias_get: G,
    default: Option<Value>,
) -> Option<Value>
where
    C: FnMut(Value, Value) -> Option<Value>,
    A: IntoIterator<Item = Value>,
    G: FnMut(Value) -> Option<Value>,
{
    if let Some(value) = direct.value {
        return Some(value);
    }

    if let Some(category) = direct.category
        && let Some(value) = category_get(category, prop)
        && !value.is_nil()
    {
        return Some(value);
    }

    for alias in aliases {
        if let Some(value) = alias_get(alias)
            && !value.is_nil()
        {
            return Some(value);
        }
    }

    default
}

/// Interned `category`, resolved once: [`resolve_effective_char_property`] runs
/// per property lookup, and re-interning the name there costs a registry lock
/// and a hash on the syntax scanner's run-refill path.
pub(crate) fn category_sym_id() -> SymId {
    static ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *ID.get_or_init(|| neovm_value::intern::intern("category"))
}

/// GNU `textget` (`src/intervals.c` `lookup_char_property` with
/// `textprop = true`) for ONE property, snapshotted for the duration of one
/// scan.
///
/// The syntax scanner cannot reach the property builtins per character: it runs
/// under a plain `&Buffer` and reads its property once per character scanned.
/// Without a shared resolver it read the property raw and disagreed with
/// `get-char-property` about the same character -- notably for the CC Mode
/// `category` indirection. This carries the same three fallbacks `textget`
/// applies, so scanner and property API resolve a character identically by
/// construction.
///
/// `char-property-alias-alist` and `default-text-properties` are read ONCE, at
/// snapshot time, rather than per lookup as in GNU. No Lisp runs during a scan
/// (`syntax-propertize` has already finished by then), which is the same
/// immutability invariant the scanner's property-run cache and its ASCII syntax
/// memo already depend on. Anything that does run Lisp mid-scan -- the
/// `find-word-boundary-function-table` callback -- takes a fresh snapshot for
/// each probe, exactly as it already rebuilds the run cache.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct CharPropertyResolver<'a> {
    obarray: &'a Obarray,
    prop: Value,
    /// `(cdr (assq PROP char-property-alias-alist))` at snapshot time.
    aliases: Value,
    /// `(plist-get default-text-properties PROP)` at snapshot time.
    default: Option<Value>,
}

impl<'a> CharPropertyResolver<'a> {
    #[doc(hidden)]
    pub fn snapshot<Vars: EditVariableRead<'a>>(
        vars: Vars,
        buffers: &BufferManager,
        prop: Value,
    ) -> Self {
        Self::snapshot_for_target_buffer(vars, buffers.current_buffer(), prop)
    }

    fn snapshot_for_buffer<Vars: EditVariableRead<'a>>(
        vars: Vars,
        buf: &crate::buffer::buffer::Buffer,
        prop: Value,
    ) -> Self {
        Self::snapshot_for_target_buffer(vars, Some(buf), prop)
    }

    fn snapshot_for_target_buffer<Vars: EditVariableRead<'a>>(
        vars: Vars,
        target_buf: Option<&crate::buffer::buffer::Buffer>,
        prop: Value,
    ) -> Self {
        let obarray = vars.obarray();
        let aliases = textprop_variable_value_for_buffer(
            vars,
            target_buf,
            TextPropertyControlVariable::CharPropertyAliasAlist,
        )
        .and_then(|value| assq_rest(value, prop))
        .unwrap_or(Value::NIL);
        let default = textprop_variable_value_for_buffer(
            vars,
            target_buf,
            TextPropertyControlVariable::DefaultTextProperties,
        )
        .filter(|value| value.is_cons())
        .and_then(|defaults| plist_get_value(defaults, prop));
        Self {
            obarray,
            prop,
            aliases,
            default,
        }
    }

    /// Whether run coalescing is sound for this snapshot: no aliases (they
    /// widen the watched-key set) and no `default-text-properties` fallback
    /// (a key-free INTERVAL resolves to the default while a GAP resolves to
    /// nothing, so merging across that edge would blur two values).
    #[doc(hidden)]
    pub fn supports_presence_coalescing(&self) -> bool {
        !self.aliases.is_cons() && self.default.is_none()
    }

    /// Resolve the property from one interval's plist.
    ///
    /// Callers pass the plist of the interval covering the position, never a
    /// synthesized one: GNU's `update_syntax_table` returns early when
    /// `interval_of` finds no interval, so a position outside every interval
    /// gets no property at all -- not even the `default-text-properties`
    /// fallback.
    #[inline]
    #[doc(hidden)]
    pub fn resolve_borrowed_interval_plist(
        &self,
        plist: BorrowedIntervalPlist<'_>,
    ) -> Option<Value> {
        let direct = DirectCharProperties::from_borrowed_plist(plist, self.prop);
        self.resolve_interval_properties(direct, |name| plist.get_eq(name))
    }

    #[inline]
    fn resolve_interval_properties(
        &self,
        direct: DirectCharProperties,
        alias_get: impl FnMut(Value) -> Option<Value>,
    ) -> Option<Value> {
        if let Some(value) = direct.value {
            return Some(value);
        }
        // The overwhelmingly common shape: no direct entry, no category, and
        // both control variables nil. Kept inline and ahead of the fallback
        // machinery because the syntax scanner reaches here once per property
        // run, and once per character on the byte-addressed scanners.
        if direct.category.is_none() && !self.aliases.is_cons() && self.default.is_none() {
            return None;
        }
        self.resolve_fallbacks(direct, alias_get)
    }

    /// The `category` / alias / `default-text-properties` tail, outlined so the
    /// common answer above stays inlinable into the scanners.
    #[inline(never)]
    fn resolve_fallbacks(
        &self,
        direct: DirectCharProperties,
        alias_get: impl FnMut(Value) -> Option<Value>,
    ) -> Option<Value> {
        resolve_effective_char_property(
            direct,
            |category, property| {
                let category_id = symbol_id_for_property_lookup(category)?;
                let property_id = symbol_id_for_property_lookup(property)?;
                self.obarray.get_property_id(category_id, property_id)
            },
            self.prop,
            cycle_safe_alias_iter(self.aliases),
            alias_get,
            self.default,
        )
    }

    /// Classify whether attached overlays in `overlays` can resolve a non-nil
    /// value for `self.prop`, distinguishing `DirectOnly` from `MayUseCategory`
    /// using the owner-maintained distinct category symbol summary so endpoint
    /// filters can omit `'category` when no live category carries `self.prop`.
    #[inline]
    fn overlay_presence(
        &self,
        overlays: &crate::buffer::overlay::OverlayList,
    ) -> OverlayPropertyPresence {
        let category = Value::from_sym_id(category_sym_id());
        let category_supplies_prop = !eq_value(&self.prop, &category)
            && overlays.may_contain_property(category)
            && symbol_id_for_property_lookup(self.prop).is_some_and(|prop_id| {
                overlays.any_category_symbol(|cat_id| {
                    self.obarray
                        .get_property_id(cat_id, prop_id)
                        .is_some_and(|value| !value.is_nil())
                })
            });
        if category_supplies_prop {
            return OverlayPropertyPresence::MayUseCategory;
        }
        if overlays.may_contain_property(self.prop)
            || cycle_safe_alias_iter(self.aliases).any(|alias| overlays.may_contain_property(alias))
        {
            return OverlayPropertyPresence::DirectOnly;
        }
        OverlayPropertyPresence::Absent
    }

    #[inline]
    fn may_exist_in_overlays(&self, overlays: &crate::buffer::overlay::OverlayList) -> bool {
        self.overlay_presence(overlays) != OverlayPropertyPresence::Absent
    }
}

/// How attached overlays in a buffer may contribute a queried property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayPropertyPresence {
    /// Neither `prop`, any alias, nor any live `'category` symbol supplies `prop`.
    Absent,
    /// Only direct `prop` or alias keys on overlays can supply `prop`; no live
    /// `'category` symbol carries `prop`, so endpoint sweeps omit `'category`.
    DirectOnly,
    /// At least one live `'category` symbol carries a non-nil `prop`.
    MayUseCategory,
}

/// Pre-snapshotted overlay priority policy for a target buffer.
enum OverlayPriorityPolicy<'a> {
    /// Neither `'priority`, `'category` supplying `'priority`, nor any priority
    /// alias exists on any overlay in this buffer.
    UniformZero,
    /// Snapshot of `'priority` resolution for this buffer.
    Resolved(CharPropertyResolver<'a>),
}

impl<'a> OverlayPriorityPolicy<'a> {
    /// Snapshot using `current_buffer`'s `char-property-alias-alist`, matching
    /// GNU `get_char_property_and_overlay` (`src/textprop.c`), which does not
    /// switch `current_buffer` when querying a non-current buffer object.
    fn snapshot<Vars: EditVariableRead<'a>>(
        vars: Vars,
        buffers: &BufferManager,
        overlays: &crate::buffer::overlay::OverlayList,
    ) -> Self {
        let priority_sym = Value::from_sym_id(neovm_value::intern::WellKnown::Priority.id());
        let resolver = CharPropertyResolver::snapshot(vars, buffers, priority_sym);
        if resolver.may_exist_in_overlays(overlays) {
            Self::Resolved(resolver)
        } else {
            Self::UniformZero
        }
    }

    /// Snapshot using `buf`'s `char-property-alias-alist`, matching GNU
    /// `Fnext_single_char_property_change` / `Fprevious_single_char_property_change`
    /// (`src/textprop.c`), which temporarily bind `current_buffer` to `buf`.
    fn snapshot_for_buffer<Vars: EditVariableRead<'a>>(
        vars: Vars,
        buf: &crate::buffer::buffer::Buffer,
    ) -> Self {
        let priority_sym = Value::from_sym_id(neovm_value::intern::WellKnown::Priority.id());
        let resolver = CharPropertyResolver::snapshot_for_buffer(vars, buf, priority_sym);
        if resolver.may_exist_in_overlays(&buf.overlays) {
            Self::Resolved(resolver)
        } else {
            Self::UniformZero
        }
    }
}

/// Small inline collection of direct plist keys that can affect
/// `get-char-property(pos, prop)` (`prop`, `'category`, and any aliases in
/// `char-property-alias-alist`). Avoids heap allocation for the common case of
/// 0–2 aliases.
enum CharPropertyWatchKeys {
    Inline { keys: [Value; 4], len: usize },
    Heap(Vec<Value>),
}

impl CharPropertyWatchKeys {
    fn from_prop_and_aliases(prop: Value, aliases: Value, include_category: bool) -> Self {
        let category = Value::from_sym_id(category_sym_id());
        let mut keys = [Value::NIL; 4];
        keys[0] = prop;
        let mut len = 1;
        if include_category && !eq_value(&prop, &category) {
            keys[len] = category;
            len += 1;
        }
        let mut heap: Option<Vec<Value>> = None;
        for alias in cycle_safe_alias_iter(aliases) {
            if let Some(vec) = heap.as_mut() {
                if !vec.iter().any(|existing| eq_value(existing, &alias)) {
                    vec.push(alias);
                }
            } else if !keys[..len]
                .iter()
                .any(|existing| eq_value(existing, &alias))
            {
                if len < keys.len() {
                    keys[len] = alias;
                    len += 1;
                } else {
                    let mut vec = Vec::with_capacity(8);
                    vec.extend_from_slice(&keys[..len]);
                    vec.push(alias);
                    heap = Some(vec);
                }
            }
        }
        match heap {
            Some(vec) => Self::Heap(vec),
            None => Self::Inline { keys, len },
        }
    }

    #[inline]
    fn as_slice(&self) -> &[Value] {
        match self {
            Self::Inline { keys, len } => &keys[..*len],
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

impl<'a> CharPropertyResolver<'a> {
    fn watch_keys(&self) -> CharPropertyWatchKeys {
        CharPropertyWatchKeys::from_prop_and_aliases(self.prop, self.aliases, true)
    }

    fn overlay_watch_keys(&self, presence: OverlayPropertyPresence) -> CharPropertyWatchKeys {
        CharPropertyWatchKeys::from_prop_and_aliases(
            self.prop,
            self.aliases,
            presence == OverlayPropertyPresence::MayUseCategory,
        )
    }

    #[inline]
    fn resolve_overlay_plist(&self, plist: Value) -> Value {
        let direct = DirectCharProperties::from_plist(plist, self.prop);
        if let Some(value) = direct.value {
            return value;
        }
        if direct.category.is_none() && !self.aliases.is_cons() {
            return Value::NIL;
        }
        resolve_effective_char_property(
            direct,
            |category, property| {
                let category_id = symbol_id_for_property_lookup(category)?;
                let property_id = symbol_id_for_property_lookup(property)?;
                self.obarray.get_property_id(category_id, property_id)
            },
            self.prop,
            cycle_safe_alias_iter(self.aliases),
            |name| plist_get_value(plist, name),
            None,
        )
        .unwrap_or(Value::NIL)
    }

    #[inline]
    fn resolve_buffer_text_at_char_pos(
        &self,
        buf: &crate::buffer::buffer::Buffer,
        char_pos: CharPos0,
        domain: BufferPropertyLookupDomain,
    ) -> Value {
        let no_accessible_text = domain == BufferPropertyLookupDomain::Accessible
            && buf.accessible_emacs_byte_region().range().is_empty();
        if no_accessible_text {
            return self.default.unwrap_or(Value::NIL);
        }
        buf.with_point_text_property_read(char_pos, |point| {
            let direct = DirectCharProperties::from_getter(|name| point.get(name), self.prop);
            self.resolve_interval_properties(direct, |name| point.get(name))
                .unwrap_or(Value::NIL)
        })
    }
}

/// The property carrier determines whether GNU's text defaults are eligible.
/// Text and overlay callers share direct/category/alias precedence, but only
/// text consults `default-text-properties` (GNU intervals.c:1741-1742).
/// This carries no mutator state and may be shared across threads.
// The A' visibility widening must expand before the EnumIter derive:
// strum copies the enum visibility into the generated `...Iter` type, so a
// derive-first order pairs a private iterator with the widened enum and
// fails E0446 under workspace all-targets feature unification.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[cfg_attr(test, derive(strum::EnumIter))]
enum CharPropertyCarrier {
    Text,
    /// Exercised by `test-support` carrier-matrix tests; production overlay
    /// lookups use `CharPropertyResolver::resolve_overlay_plist` directly.
    #[allow(dead_code)]
    Overlay,
}
static_assertions::assert_impl_all!(CharPropertyCarrier: Send, Sync);

#[cfg(any(test, feature = "test-support"))]
impl CharPropertyCarrier {
    /// Every carrier, for tests that check each variant's behavior.
    pub fn iter() -> impl Iterator<Item = CharPropertyCarrier> {
        [CharPropertyCarrier::Text, CharPropertyCarrier::Overlay].into_iter()
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn lookup_char_property_from_direct<'a, F, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    mut direct_get: F,
    prop: Value,
    carrier: CharPropertyCarrier,
) -> Value
where
    F: FnMut(Value) -> Option<Value>,
{
    let obarray = vars.obarray();
    let direct = DirectCharProperties::from_getter(&mut direct_get, prop);
    // GNU `lookup_char_property` (src/intervals.c) scans the interval plist
    // FIRST and returns on a direct hit, reading `char-property-alias-alist`
    // and `default-text-properties` only on a miss. A direct hit is the common
    // case (font-lock gives every char a `face`), and those two reads are
    // buffer-local variable lookups -- so short-circuit before them rather than
    // computing both eagerly on every call.
    if let Some(value) = direct.value {
        return value;
    }
    let aliases = current_textprop_variable_value(
        vars,
        buffers,
        TextPropertyControlVariable::CharPropertyAliasAlist,
    )
    .and_then(|value| assq_rest(value, prop))
    .unwrap_or(Value::NIL);
    let alias_iter = cycle_safe_alias_iter(aliases);
    let default = match carrier {
        CharPropertyCarrier::Text => current_textprop_variable_value(
            vars,
            buffers,
            TextPropertyControlVariable::DefaultTextProperties,
        )
        .filter(|value| value.is_cons())
        .and_then(|defaults| plist_get_value(defaults, prop)),
        CharPropertyCarrier::Overlay => None,
    };
    resolve_effective_char_property(
        direct,
        |category, property| {
            let category_id = symbol_id_for_property_lookup(category)?;
            let property_id = symbol_id_for_property_lookup(property)?;
            obarray.get_property_id(category_id, property_id)
        },
        prop,
        alias_iter,
        &mut direct_get,
        default,
    )
    .unwrap_or(Value::NIL)
}

/// Resolve a char/text property from an interval's plist (in slice form),
/// resolving through a `category` symbol just like GNU `textget`
/// (`lookup_char_property` with `textprop = true`).  Used when collecting
/// `modification-hooks` from text-property intervals so a `category' interval
/// contributes the category symbol's `modification-hooks' property.
pub(crate) fn lookup_text_property_from_plist_slice<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    plist: &[(Value, Value)],
    prop: Value,
) -> Value {
    lookup_char_property_from_direct(
        vars,
        buffers,
        |name| plist_slice_get_value(plist, name),
        prop,
        CharPropertyCarrier::Text,
    )
}

fn lookup_string_text_property<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    table: &TextPropertyTable,
    char_pos: usize,
    prop: Value,
) -> Value {
    lookup_char_property_from_direct(
        vars,
        buffers,
        |name| table.get_property_at_char_pos(string_char_pos(char_pos), name),
        prop,
        CharPropertyCarrier::Text,
    )
}

fn lookup_buffer_text_property_at_char_pos<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::buffer::Buffer,
    char_pos: CharPos0,
    prop: Value,
    domain: BufferPropertyLookupDomain,
) -> Value {
    // GNU textprop.c:161-163 makes an empty accessible region have no
    // interval plist, even when a real character follows its sole position.
    // The widened get_local_map lookup (intervals.c:2191-2200) uses FullBuffer.
    let no_accessible_text = domain == BufferPropertyLookupDomain::Accessible
        && buf.accessible_emacs_byte_region().range().is_empty();
    let default_only = || {
        current_textprop_variable_value(
            vars,
            buffers,
            TextPropertyControlVariable::DefaultTextProperties,
        )
        .filter(|value| value.is_cons())
        .and_then(|defaults| plist_get_value(defaults, prop))
        .unwrap_or(Value::NIL)
    };
    if no_accessible_text {
        return default_only();
    }
    buf.with_point_text_property_read(char_pos, |point| {
        // When the interval at `char_pos` has an empty plist (including any
        // buffer without a text-property tree), neither `prop`, `category`,
        // nor any alias in `char-property-alias-alist` can match it; only
        // `default-text-properties` can supply a value.
        if point.is_empty() {
            return default_only();
        }
        lookup_char_property_from_direct(
            vars,
            buffers,
            |name| point.get(name),
            prop,
            CharPropertyCarrier::Text,
        )
    })
}

pub(crate) fn lookup_buffer_text_property<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::buffer::Buffer,
    byte_pos: usize,
    prop: Value,
) -> Value {
    lookup_buffer_text_property_at_emacs_byte_pos(
        vars,
        buffers,
        buf,
        EmacsBytePos::new(byte_pos),
        prop,
    )
}

pub(crate) fn lookup_buffer_text_property_at_emacs_byte_pos<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::buffer::Buffer,
    byte_pos: EmacsBytePos,
    prop: Value,
) -> Value {
    // Resolve a cheap negative before converting bytes to characters.
    // When the native index is uncertain, read the seated plist.
    let char_pos = std::cell::OnceCell::new();
    lookup_char_property_from_direct(
        vars,
        buffers,
        |name| {
            if buf.text_props_can_prove_name_absent_without_plist_read(name) {
                return None;
            }
            let pos = *char_pos.get_or_init(|| buf.emacs_byte_pos_to_char_pos_clamped(byte_pos));
            buf.with_interval_plist_at_char_pos(pos, |plist| {
                plist.and_then(|plist| plist.get_eq(name))
            })
        },
        prop,
        CharPropertyCarrier::Text,
    )
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn lookup_overlay_property<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    overlay_val: Value,
    prop: Value,
) -> Value {
    let plist = overlay_val
        .as_overlay_data()
        .map_or(Value::NIL, |d| d.plist);
    let direct = DirectCharProperties::from_plist(plist, prop);
    if let Some(value) = direct.value {
        return value;
    }
    let obarray = vars.obarray();
    let aliases = current_textprop_variable_value(
        vars,
        buffers,
        TextPropertyControlVariable::CharPropertyAliasAlist,
    )
    .and_then(|value| assq_rest(value, prop))
    .unwrap_or(Value::NIL);
    if direct.category.is_none() && !aliases.is_cons() {
        return Value::NIL;
    }
    let alias_iter = cycle_safe_alias_iter(aliases);
    resolve_effective_char_property(
        direct,
        |category, property| {
            let category_id = symbol_id_for_property_lookup(category)?;
            let property_id = symbol_id_for_property_lookup(property)?;
            obarray.get_property_id(category_id, property_id)
        },
        prop,
        alias_iter,
        |name| plist_get_value(plist, name),
        None,
    )
    .unwrap_or(Value::NIL)
}

/// Convert a 1-based Elisp char position to a 0-based byte position.
///
/// This is only valid after GNU-style range validation.  Text-property
/// builtins must not clamp positions: GNU `validate_interval_range` signals
/// `args-out-of-range` for invalid positions.
fn elisp_pos_to_byte(buf: &crate::buffer::buffer::Buffer, pos: LispCharPos1) -> EmacsBytePos {
    debug_assert!(pos.as_i64() >= 1);
    buffer_char_to_emacs_byte_pos(buf, pos.to_char_pos())
}

fn validated_lisp_char_pos(pos: i64) -> LispCharPos1 {
    debug_assert!(pos >= 1);
    LispCharPos1::from_one_based_usize(usize::try_from(pos).expect("Lisp position fits usize"))
}

pub(crate) fn elisp_pos_to_byte_clipped_full(
    buf: &crate::buffer::buffer::Buffer,
    pos: LispCharPos1,
) -> EmacsBytePos {
    let max = buf.z_lisp_char_pos().as_i64();
    let clipped = validated_lisp_char_pos(pos.as_i64().clamp(1, max));
    elisp_pos_to_byte(buf, clipped)
}

pub(crate) fn elisp_range_to_byte_clipped_full(
    buf: &crate::buffer::buffer::Buffer,
    mut beg: i64,
    mut end: i64,
) -> EmacsByteRange {
    if beg > end {
        std::mem::swap(&mut beg, &mut end);
    }
    let max = buf.z_lisp_char_pos().as_i64();
    let clipped_beg = beg.clamp(1, max);
    let clipped_end = end.clamp(clipped_beg, max);
    EmacsByteRange::new(
        elisp_pos_to_byte(buf, validated_lisp_char_pos(clipped_beg)),
        elisp_pos_to_byte(buf, validated_lisp_char_pos(clipped_end)),
    )
}

fn args_out_of_range_point(pos: i64) -> Flow {
    signal(LispCondition::ArgsOutOfRange, vec![Value::fixnum(pos)])
}

fn args_out_of_range_point_pair(pos0: Value) -> Flow {
    signal(LispCondition::ArgsOutOfRange, vec![pos0, pos0])
}

fn args_out_of_range_range(begin0: Value, end0: Value) -> Flow {
    signal(LispCondition::ArgsOutOfRange, vec![begin0, end0])
}

#[doc(hidden)]
pub fn validate_string_point_raw(
    s: &neovm_value::heap_types::LispString,
    pos: i64,
    pos0: Value,
) -> Result<usize, Flow> {
    validate_string_char_pos_raw(s, pos, pos0).map(CharPos0::get)
}

pub(crate) fn validate_string_char_pos_raw(
    s: &neovm_value::heap_types::LispString,
    pos: i64,
    pos0: Value,
) -> Result<CharPos0, Flow> {
    let len = s.schars() as i64;
    if !(0 <= pos && pos <= len) {
        return Err(args_out_of_range_point_pair(pos0));
    }
    Ok(string_char_pos(pos as usize))
}

fn validate_string_range(
    s: &neovm_value::heap_types::LispString,
    beg: i64,
    end: i64,
    beg0: Value,
    end0: Value,
) -> Result<Option<CharRange>, Flow> {
    if beg == end {
        return Ok(None);
    }
    let (start, finish) = if beg > end { (end, beg) } else { (beg, end) };
    let len = s.schars() as i64;
    if !(0 <= start && start <= finish && finish <= len) {
        return Err(args_out_of_range_range(beg0, end0));
    }
    Ok(Some(CharRange::new(
        string_char_pos(start as usize),
        string_char_pos(finish as usize),
    )))
}

#[doc(hidden)]
pub fn validate_buffer_point(buf: &crate::buffer::buffer::Buffer, pos: i64) -> Result<usize, Flow> {
    validate_buffer_point_raw(buf, pos, Value::fixnum(pos))
}

pub(crate) fn validate_buffer_point_raw(
    buf: &crate::buffer::buffer::Buffer,
    pos: i64,
    _pos0: Value,
) -> Result<usize, Flow> {
    validate_buffer_point_emacs_byte_pos_raw(buf, pos, _pos0).map(EmacsBytePos::get)
}

/// Char-native sibling of [`validate_buffer_point_emacs_byte_pos_raw`].
pub(crate) fn validate_buffer_point_char_pos_raw(
    buf: &crate::buffer::buffer::Buffer,
    pos: i64,
    _pos0: Value,
) -> Result<crate::buffer::CharPos0, Flow> {
    let point_min = buf.point_min_lisp_char_pos().as_i64();
    let point_max = buf.point_max_lisp_char_pos().as_i64();
    if !(point_min <= pos && pos <= point_max) {
        return Err(args_out_of_range_point(pos));
    }
    Ok(crate::buffer::CharPos0::from_lisp(validated_lisp_char_pos(
        pos,
    )))
}

pub(crate) fn validate_buffer_point_emacs_byte_pos_raw(
    buf: &crate::buffer::buffer::Buffer,
    pos: i64,
    _pos0: Value,
) -> Result<EmacsBytePos, Flow> {
    let point_min = buf.point_min_lisp_char_pos().as_i64();
    let point_max = buf.point_max_lisp_char_pos().as_i64();
    if !(point_min <= pos && pos <= point_max) {
        return Err(args_out_of_range_point(pos));
    }
    Ok(elisp_pos_to_byte(buf, validated_lisp_char_pos(pos)))
}

#[doc(hidden)]
pub fn validate_buffer_property_point_raw(
    buf: &crate::buffer::buffer::Buffer,
    pos: i64,
    pos0: Value,
) -> Result<usize, Flow> {
    validate_buffer_property_point_emacs_byte_pos_raw(buf, pos, pos0).map(EmacsBytePos::get)
}

/// Char-native sibling of
/// [`validate_buffer_property_point_emacs_byte_pos_raw`]: the same bounds
/// check without the char->byte conversion. GNU's textprop entry points
/// (`validate_interval_range`) work purely in character positions — the
/// interval tree is char-indexed — so a property read needs NO byte position
/// at all; converting to bytes and back was two anchored scans per lookup.
pub(crate) fn validate_buffer_property_point_char_pos_raw(
    buf: &crate::buffer::buffer::Buffer,
    pos: i64,
    pos0: Value,
) -> Result<crate::buffer::CharPos0, Flow> {
    let point_min = buf.point_min_lisp_char_pos().as_i64();
    let point_max = buf.point_max_lisp_char_pos().as_i64();
    if !(point_min <= pos && pos <= point_max) {
        return Err(args_out_of_range_point_pair(pos0));
    }
    Ok(crate::buffer::CharPos0::from_lisp(validated_lisp_char_pos(
        pos,
    )))
}

pub(crate) fn validate_buffer_property_point_emacs_byte_pos_raw(
    buf: &crate::buffer::buffer::Buffer,
    pos: i64,
    pos0: Value,
) -> Result<EmacsBytePos, Flow> {
    let point_min = buf.point_min_lisp_char_pos().as_i64();
    let point_max = buf.point_max_lisp_char_pos().as_i64();
    if !(point_min <= pos && pos <= point_max) {
        return Err(args_out_of_range_point_pair(pos0));
    }
    Ok(elisp_pos_to_byte(buf, validated_lisp_char_pos(pos)))
}

fn validate_buffer_property_range(
    buf: &crate::buffer::buffer::Buffer,
    beg: i64,
    end: i64,
    beg0: Value,
    end0: Value,
) -> Result<Option<EmacsByteRange>, Flow> {
    validate_buffer_property_emacs_byte_range(buf, beg, end, beg0, end0)
}

fn validate_buffer_property_emacs_byte_range(
    buf: &crate::buffer::buffer::Buffer,
    beg: i64,
    end: i64,
    beg0: Value,
    end0: Value,
) -> Result<Option<EmacsByteRange>, Flow> {
    if beg == end {
        return Ok(None);
    }
    let (start, finish) = if beg > end { (end, beg) } else { (beg, end) };
    let point_min = buf.point_min_lisp_char_pos().as_i64();
    let point_max = buf.point_max_lisp_char_pos().as_i64();
    if !(point_min <= start && start <= finish && finish <= point_max) {
        return Err(args_out_of_range_range(beg0, end0));
    }
    Ok(Some(EmacsByteRange::new(
        elisp_pos_to_byte(buf, validated_lisp_char_pos(start)),
        elisp_pos_to_byte(buf, validated_lisp_char_pos(finish)),
    )))
}

/// Convert a 0-based byte position to a 1-based Elisp char position.
#[doc(hidden)]
pub fn byte_to_elisp_pos(buf: &crate::buffer::buffer::Buffer, byte_pos: EmacsBytePos) -> i64 {
    buf.emacs_byte_pos_to_lisp_char_pos(byte_pos).as_i64()
}

pub(crate) fn resolve_buffer_id_in_buffers(
    buffers: &BufferManager,
    object: Option<&Value>,
) -> Result<BufferId, Flow> {
    match object {
        None => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_nil() => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_buffer() => v
            .as_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("Invalid buffer")])),
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("bufferp"), *other],
        )),
    }
}

fn resolve_text_property_buffer_id_in_buffers(
    buffers: &BufferManager,
    object: Option<&Value>,
) -> Result<BufferId, Flow> {
    match object {
        None => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_nil() => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_buffer() => v
            .as_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("Invalid buffer")])),
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("buffer-or-string-p"), *other],
        )),
    }
}

/// How the caller resolves a WINDOW-designated char-property OBJECT.
///
/// The edit layer owns no display state. A core caller that owns the frame
/// manager supplies a lookup through this caller-provided closure; edit-only
/// callers answer `NotAvailable`. The two failure answers preserve GNU's error
/// split: a WINDOW object is a wrong-type object when the caller has no display
/// state, while a caller with frames reports a dead or unknown window as
/// `window-live-p`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WindowBufferLookup {
    /// The caller has no display state: every WINDOW object is wrong-type.
    NotAvailable,
    /// The caller has display state but the id names no live window
    /// (deleted/unknown window; GNU `XWINDOW(w)->contents` is `Qnil`).
    Missing,
    /// The live window is an internal (non-leaf) split container whose
    /// GNU `XWINDOW(w)->contents` is its first child window.
    Internal(WindowId),
    /// The live leaf window's buffer.
    Buffer(BufferId),
}

fn resolve_char_property_target_in_state<F: Fn(WindowId) -> WindowBufferLookup>(
    window_lookup: F,
    buffers: &BufferManager,
    object: Option<&Value>,
) -> Result<(BufferId, Option<WindowId>), Flow> {
    match object {
        None => buffers
            .current_buffer()
            .map(|b| (b.id, None))
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_nil() => buffers
            .current_buffer()
            .map(|b| (b.id, None))
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_buffer() => v
            .as_buffer_id()
            .map(|id| (id, None))
            .ok_or_else(|| signal("error", vec![Value::string("Invalid buffer")])),
        Some(v) if v.is_window() => {
            let wid = WindowId(v.as_window_id().expect("window value has an id"));
            match window_lookup(wid) {
                WindowBufferLookup::NotAvailable => Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("buffer-or-string-p"), *v],
                )),
                WindowBufferLookup::Missing | WindowBufferLookup::Internal(_) => Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("window-live-p"), *v],
                )),
                WindowBufferLookup::Buffer(buffer_id) => Ok((buffer_id, Some(wid))),
            }
        }
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("buffer-or-string-p"), *other],
        )),
    }
}

/// Property names the text-property builtins look up on every call, interned
/// once: `Value::symbol("...")` hashed the name through the obarray on each
/// use (about 140 instructions), inside per-overlay loops for `window` (U2.8).
macro_rules! textprop_cached_symbol {
    ($fn_name:ident, $name:literal) => {
        #[inline(always)]
        fn $fn_name() -> Value {
            static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> =
                std::sync::OnceLock::new();
            Value::from_sym_id(*SYMBOL.get_or_init(|| neovm_value::intern::intern($name)))
        }
    };
}
textprop_cached_symbol!(modification_hooks_prop, "modification-hooks");
textprop_cached_symbol!(insert_behind_hooks_prop, "insert-behind-hooks");
textprop_cached_symbol!(insert_in_front_hooks_prop, "insert-in-front-hooks");
textprop_cached_symbol!(face_prop, "face");
textprop_cached_symbol!(display_prop, "display");

/// Interned-once ids for the read-only verification walk — it runs on
/// every text-property mutation builtin and re-hashed these names per
/// call.
#[inline(always)]
fn inhibit_read_only_sym() -> neovm_value::intern::SymId {
    static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    *SYMBOL.get_or_init(|| neovm_value::intern::intern("inhibit-read-only"))
}

#[inline(always)]
fn read_only_sym() -> neovm_value::intern::SymId {
    static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    *SYMBOL.get_or_init(|| neovm_value::intern::intern("read-only"))
}

#[inline(always)]
fn inhibit_modification_hooks_sym() -> neovm_value::intern::SymId {
    static SYMBOL: std::sync::OnceLock<neovm_value::intern::SymId> = std::sync::OnceLock::new();
    *SYMBOL.get_or_init(|| neovm_value::intern::intern("inhibit-modification-hooks"))
}

pub(crate) fn current_buffer_id_in_buffers(buffers: &BufferManager) -> Result<BufferId, Flow> {
    buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))
}

pub(crate) fn expect_overlay(value: &Value) -> Result<Value, Flow> {
    if !value.is_overlay() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("overlayp"), *value],
        ));
    }
    Ok(*value)
}

pub(crate) fn resolve_overlay_buffer_id(overlay_val: Value) -> Option<BufferId> {
    overlay_val.as_overlay_data().and_then(|d| d.buffer)
}

pub(crate) fn ensure_marker_points_into_buffer(
    buffers: &BufferManager,
    value: &Value,
    buffer_id: BufferId,
) -> Result<(), Flow> {
    let Some((Some(marker_buffer_id), _, _)) = super::marker::marker_logical_fields(value) else {
        return Ok(());
    };
    if buffers.get(marker_buffer_id).is_none() {
        return Ok(());
    }
    if marker_buffer_id == buffer_id {
        return Ok(());
    }
    Err(signal(
        "error",
        vec![Value::string("Marker points into wrong buffer"), *value],
    ))
}

/// Check if the OBJECT argument is a string.  Returns Some(Value) if so.
pub(crate) fn is_string_object(object: Option<&Value>) -> Option<Value> {
    match object {
        Some(v) if v.is_string() => Some(*v),
        _ => None,
    }
}

#[doc(hidden)]
pub fn string_char_to_elisp_pos(
    _s: &neovm_value::heap_types::LispString,
    char_pos: CharPos0,
) -> i64 {
    char_pos.get() as i64
}

/// Write back a modified TextPropertyTable to string text properties.
#[doc(hidden)]
pub fn save_string_props_for_value(value: Value, table: TextPropertyTable) {
    set_string_text_properties_table_for_value(value, table);
}

/// Iterate a plist (alternating key value key value ...) from a list or vec.
/// Returns pairs of (property-name, value).
fn plist_pairs(plist: &Value) -> Result<Vec<(Value, Value)>, Flow> {
    if plist.is_nil() {
        return Ok(Vec::new());
    }
    if !plist.is_cons() {
        return Ok(vec![(expect_property_key(plist)?, Value::NIL)]);
    }

    let mut pairs = Vec::new();
    let mut tail = *plist;
    loop {
        if !tail.is_cons() {
            break;
        }
        let name = tail.cons_car();
        let rest = tail.cons_cdr();
        if !rest.is_cons() {
            return Err(signal(
                LispCondition::Error,
                vec![Value::string("Odd length text property list")],
            ));
        }
        pairs.push((expect_property_key(&name)?, rest.cons_car()));
        tail = rest.cons_cdr();
    }
    Ok(pairs)
}

fn plist_names_for_remove(plist: Value) -> Vec<Value> {
    let mut names = Vec::new();
    let mut tail = plist;
    while tail.is_cons() {
        names.push(tail.cons_car());
        tail = tail.cons_cdr();
        if tail.is_cons() {
            tail = tail.cons_cdr();
        } else {
            break;
        }
    }
    names
}

fn list_names_for_remove(list: Value) -> Vec<Value> {
    let mut names = Vec::new();
    let mut tail = list;
    while tail.is_cons() {
        names.push(tail.cons_car());
        tail = tail.cons_cdr();
    }
    names
}

// ===========================================================================
// Text property builtins
// ===========================================================================

/// GNU `verify_interval_modification` (textprop.c:2184), restricted to the
/// read-only check.  Walks intervals overlapping `[byte_start, byte_end)`
/// in BUF_ID and signals `text-read-only` if any interval has a non-nil
/// `read-only` property that is not silenced by either the
/// `inhibit-read-only` interval property or the dynamic
/// `inhibit-read-only` variable.
#[doc(hidden)]
pub fn verify_text_read_only_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf_id: BufferId,
    byte_start: usize,
    byte_end: usize,
) -> Result<(), Flow> {
    verify_text_read_only_emacs_byte_range_in_state(
        vars,
        buffers,
        buf_id,
        EmacsByteRange::new(EmacsBytePos::new(byte_start), EmacsBytePos::new(byte_end)),
    )
}

#[doc(hidden)]
pub fn verify_text_read_only_emacs_byte_range_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf_id: BufferId,
    byte_range: EmacsByteRange,
) -> Result<(), Flow> {
    let obarray = vars.obarray();
    if byte_range.is_empty() {
        return Ok(());
    }
    let Some(buf) = buffers.get(buf_id) else {
        return Ok(());
    };
    // GNU `verify_interval_modification' runs only when the buffer has
    // intervals (`prepare_to_modify_buffer_1'); without them there is no
    // `read-only' to find.
    if buf.text_props_is_empty() {
        return Ok(());
    }
    let inhibit = vars
        .value_in_buffer(Some(buf), inhibit_read_only_sym())
        .unwrap_or(Value::NIL);
    // INTERVAL_GENERALLY_WRITABLE_P: when inhibit-read-only is non-nil
    // and not a list, every interval is writable regardless of its
    // read-only property.  GNU intervals.h:210.
    if !inhibit.is_nil() && !inhibit.is_cons() {
        return Ok(());
    }
    let read_only_sym = Value::from_sym_id(read_only_sym());
    let inhibit_sym = Value::from_sym_id(inhibit_read_only_sym());
    // GNU `textget`'s control variables, resolved ONCE for the walk instead
    // of per interval: no Lisp runs between here and the last interval (the
    // same invariant `CharPropertyResolver` documents), and each
    // `current_textprop_variable_value` read pays a localized-gate probe —
    // per interval it dominated large-range `put-text-property` (25% of the
    // 20k-interval bench).
    let read_only_aliases = current_textprop_variable_value(
        vars,
        buffers,
        TextPropertyControlVariable::CharPropertyAliasAlist,
    )
    .and_then(|value| assq_rest(value, read_only_sym))
    .unwrap_or(Value::NIL);
    let read_only_default = current_textprop_variable_value(
        vars,
        buffers,
        TextPropertyControlVariable::DefaultTextProperties,
    )
    .filter(|value| value.is_cons())
    .and_then(|defaults| plist_get_value(defaults, read_only_sym));
    buf.text_props_try_for_each_interval_plist_in_emacs_byte_range(byte_range, |_range, plist| {
        let direct = DirectCharProperties::from_borrowed_plist(plist, read_only_sym);
        let alias_iter = cycle_safe_alias_iter(read_only_aliases);
        let read_only = resolve_effective_char_property(
            direct,
            |category, property| {
                let category_id = symbol_id_for_property_lookup(category)?;
                let property_id = symbol_id_for_property_lookup(property)?;
                obarray.get_property_id(category_id, property_id)
            },
            read_only_sym,
            alias_iter,
            |name| plist.get_eq(name),
            read_only_default,
        )
        .unwrap_or(Value::NIL);
        if read_only.is_nil() {
            return Ok::<(), Flow>(());
        }
        // INTERVAL_EXPRESSLY_WRITABLE_P (intervals.h:217).
        let express_inhibit = plist.get_eq(inhibit_sym).unwrap_or(Value::NIL);
        if !express_inhibit.is_nil() {
            return Ok(());
        }
        if inhibit.is_cons() && value_in_list(read_only, inhibit) {
            return Ok(());
        }
        let args = if read_only.is_string() {
            vec![read_only]
        } else {
            vec![]
        };
        Err(signal(LispCondition::TextReadOnly, args))
    })?;
    Ok(())
}

fn value_in_list(needle: Value, list: Value) -> bool {
    let mut cursor = list;
    while cursor.is_cons() {
        // SAFETY: `cursor.is_cons()` just succeeded.
        let car = unsafe { cursor.cons_car_unchecked() };
        if eq_value(&car, &needle) {
            return true;
        }
        // SAFETY: `cursor` is still that cons.
        cursor = unsafe { cursor.cons_cdr_unchecked() };
    }
    false
}

/// GNU `TMEM(sym, set)` (intervals.h): if SET is a list, whether SYM is `memq`
/// it; otherwise whether SET is non-nil (`t` means "all properties").
fn text_prop_sticky_member(sym: Value, set: Value) -> bool {
    if set.is_cons() {
        value_in_list(sym, set)
    } else {
        !set.is_nil()
    }
}

/// `inhibit-read-only` silences this read-only value: never (nil), or when it
/// is a list containing the value. (The "non-nil non-list" blanket case is
/// handled by the caller before reaching here.)
fn read_only_silenced(read_only: Value, inhibit: Value) -> bool {
    inhibit.is_cons() && value_in_list(read_only, inhibit)
}

fn text_read_only_flow(read_only: Value) -> Flow {
    let args = if read_only.is_string() {
        vec![read_only]
    } else {
        vec![]
    };
    signal(LispCondition::TextReadOnly, args)
}

/// GNU `verify_interval_modification` (textprop.c:2184), the `start == end`
/// insertion case: signal `text-read-only` when inserting at `byte_pos` is
/// forbidden by the `read-only` property of the adjacent characters, honoring
/// stickiness. The char *after* blocks only when `read-only` is front-sticky;
/// the char *before* blocks unless `read-only` is rear-nonsticky (so a plain
/// `(put-text-property ... 'read-only t)` — rear-sticky by default — forbids
/// insertion right after it, while inserting before it stays allowed). This is
/// what lets minibuffer input through: the prompt is `rear-nonsticky t`.
pub(crate) fn verify_text_read_only_for_insert_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf_id: BufferId,
    byte_pos: EmacsBytePos,
) -> Result<(), Flow> {
    let Some(buf) = buffers.get(buf_id) else {
        return Ok(());
    };
    let inhibit = vars
        .value_in_buffer(Some(buf), inhibit_read_only_sym())
        .unwrap_or(Value::NIL);
    // inhibit-read-only non-nil and not a list: every modification is allowed.
    if !inhibit.is_nil() && !inhibit.is_cons() {
        return Ok(());
    }
    // GNU `prepare_to_modify_buffer_1' calls `verify_interval_modification'
    // only `if (buffer_intervals (current_buffer))'. A buffer with no text
    // properties -- the common one, and every keystroke lands here -- has no
    // `read-only' to find, and the four property lookups below cost more than
    // the insertion.
    if buf.text_props_is_empty() {
        return Ok(());
    }
    let read_only_sym = Value::from_sym_id(read_only_sym());
    let accessible = buf.accessible_emacs_byte_range();
    let begv = accessible.start().get();
    let zv = accessible.end().get();
    let pos = byte_pos.get();

    // Character after the insertion point: blocks only if `read-only` is
    // front-sticky there.
    if pos < zv {
        let after = lookup_buffer_text_property_at_emacs_byte_pos(
            vars,
            buffers,
            buf,
            byte_pos,
            read_only_sym,
        );
        if !after.is_nil() && !read_only_silenced(after, inhibit) {
            let front_sticky = lookup_buffer_text_property_at_emacs_byte_pos(
                vars,
                buffers,
                buf,
                byte_pos,
                StickinessProperty::FrontSticky.value(),
            );
            if text_prop_sticky_member(read_only_sym, front_sticky) {
                return Err(text_read_only_flow(after));
            }
        }
    }

    // Character before the insertion point: blocks unless `read-only` is
    // rear-nonsticky there (rear-sticky is the default).
    if pos > begv {
        let before_byte = EmacsBytePos::new(pos - 1);
        let before = lookup_buffer_text_property_at_emacs_byte_pos(
            vars,
            buffers,
            buf,
            before_byte,
            read_only_sym,
        );
        if !before.is_nil() && !read_only_silenced(before, inhibit) {
            let rear_nonsticky = lookup_buffer_text_property_at_emacs_byte_pos(
                vars,
                buffers,
                buf,
                before_byte,
                StickinessProperty::RearNonsticky.value(),
            );
            if !text_prop_sticky_member(read_only_sym, rear_nonsticky) {
                return Err(text_read_only_flow(before));
            }
        }
    }

    Ok(())
}

/// Resolve OBJECT-arg to a buffer and verify text-read-only over the
/// `[BEG, END)` byte range.  No-op if OBJECT is a string (text properties
/// on strings have no read-only enforcement in GNU either).
fn verify_property_change_read_only<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    args: &[Value],
    object_arg_idx: usize,
) -> Result<(), Flow> {
    if is_string_object(args.get(object_arg_idx)).is_some() {
        return Ok(());
    }
    if args.len() < 2 {
        return Ok(());
    }
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(object_arg_idx))?;
    let byte_range = {
        let buf = buffers
            .get(buf_id)
            .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
        let Some(range) = validate_buffer_property_range(buf, beg, end, args[0], args[1])? else {
            return Ok(());
        };
        range
    };
    verify_text_read_only_emacs_byte_range_in_state(vars, buffers, buf_id, byte_range)
}

fn buffer_property_range_for_args(
    buffers: &BufferManager,
    args: &[Value],
    object_arg_idx: usize,
) -> Result<Option<(BufferId, EmacsByteRange)>, Flow> {
    if is_string_object(args.get(object_arg_idx)).is_some() {
        return Ok(None);
    }
    if args.len() < 2 {
        return Ok(None);
    }
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(object_arg_idx))?;
    let Some(buf) = buffers.get(buf_id) else {
        return Err(signal(
            "error",
            vec![Value::string("Buffer does not exist")],
        ));
    };
    validate_buffer_property_range(buf, beg, end, args[0], args[1])
        .map(|range| range.map(|byte_range| (buf_id, byte_range)))
}

/// Run GNU's text-property change protocol on BUFFER: `prepare_to_modify_buffer_1`,
/// the property mutation, then `signal_after_change`.
///
/// GNU selects BUFFER under `record_unwind_current_buffer` when it is not the
/// current buffer, and records nothing when it is (textprop.c:1175-1184,
/// bug#36190), so the caller's buffer is current again on every exit,
/// including a hook, read-only or argument signal. The after-change signal
/// runs only once the before-change signal and the mutation succeeded.
///
/// `rooted` keeps heap `Value`s passed into `mutate` (such as property values
/// or plists allocated by Rust callers like `compose_region_internal`) alive
/// across `signal_before_property_change`, which invokes Lisp
/// (`undo-auto--undoable-change`, `before-change-functions`, modification
/// hooks) and can trigger GC. GNU's C locals survive via conservative stack
/// scanning (`src/composite.c:624-633`, `src/textprop.c:78-95`).
fn with_buffer_property_change<H: EditHost>(
    host: &mut H,
    buf_id: BufferId,
    byte_range: EmacsByteRange,
    rooted: &[Value],
    mutate: impl FnOnce(&mut BufferManager) -> EvalResult,
) -> EvalResult {
    let root_scope = host.save_specpdl_roots();
    for &value in rooted {
        if value.is_heap_object() {
            host.push_specpdl_root(value);
        }
    }
    let result = host.with_current_buffer_scope(buf_id, |host| {
        let change = super::editfns::text_change_for_unchanged_extent_in_manager(
            &host.edit_and_vars().0.buffers,
            buf_id,
            byte_range,
        )?;
        super::editfns::signal_before_property_change(&mut *host, change)?;
        let value = {
            let (edit, _vars) = host.edit_and_vars();
            mutate(&mut edit.buffers)?
        };
        let value_root_scope = host.save_specpdl_roots();
        if value.is_heap_object() {
            host.push_specpdl_root(value);
        }
        let after = super::editfns::signal_after_property_change(&mut *host, change);
        host.restore_specpdl_roots(value_root_scope);
        after?;
        Ok(value)
    });
    host.restore_specpdl_roots(root_scope);
    result
}

fn call_text_property_hook_lists<H: EditHost>(
    host: &mut H,
    hook_lists: Vec<Value>,
    lisp_start: i64,
    lisp_end: i64,
) -> Result<(), Flow> {
    if hook_lists.is_empty() {
        return Ok(());
    }
    let start_v = Value::fixnum(lisp_start);
    let end_v = Value::fixnum(lisp_end);
    let specpdl_count = host.specpdl_index();
    host.try_specbind_or_unwind_to(specpdl_count, inhibit_modification_hooks_sym(), Value::T)?;
    // The collected hook chains live only in this Rust Vec, and each hook
    // can unlink its own chain from the interval plist (the one-shot-hook
    // idiom) and trigger GC — freeing the conses the walk still reads. Keep
    // every chain alive under ONE root by threading the list heads onto a
    // heap list; the moving cursor stays inside a rooted chain. GNU's C
    // locals survive this via conservative stack scanning (textprop.c
    // verify_interval_modification), which the precise GC does not scan.
    let mut hook_holder = Value::NIL;
    for hook_list in hook_lists.iter().rev() {
        hook_holder = Value::cons(*hook_list, hook_holder);
    }
    let root_scope = host.save_specpdl_roots();
    host.push_specpdl_root(hook_holder);
    // Rooting the WALK CURSOR (updated per step) additionally keeps the
    // remaining chain alive even if a hook setcdr's the chain mid-walk —
    // marking is transitive from the cursor, exactly the survival GNU gets
    // from its conservatively-scanned tail local.
    let cursor_slot = host.push_specpdl_root_slot(Value::NIL);
    let result = (|| -> Result<(), Flow> {
        for hook_list in hook_lists {
            let mut cursor = hook_list;
            while cursor.is_cons() {
                host.set_specpdl_root_slot(&cursor_slot, cursor);
                let fn_v = cursor.cons_car();
                host.apply(fn_v, &[start_v, end_v])?;
                cursor = cursor.cons_cdr();
            }
        }
        Ok(())
    })();
    host.restore_specpdl_roots(root_scope);
    host.unbind_to_with_result(specpdl_count, result.map(|()| Value::NIL))
        .map(|_| ())
}

/// GNU `verify_interval_modification` for buffer text changes.
///
/// This is the interval-hook part of `prepare_to_modify_buffer_1`: for
/// non-empty changes, call `modification-hooks` before the text is changed;
/// for insertions, record `insert-behind-hooks` and `insert-in-front-hooks`
/// so `signal_after_change` can replay them after the inserted text exists.
pub(crate) fn prepare_interval_modification_for_change<H: EditHost>(
    host: &mut H,
    buf_id: BufferId,
    byte_start: EmacsBytePos,
    byte_end: EmacsBytePos,
    before_hooks: impl FnOnce(&mut H),
) -> Result<(), Flow> {
    host.edit_and_vars().0.interval_insert_behind_hooks = Value::NIL;
    host.edit_and_vars().0.interval_insert_in_front_hooks = Value::NIL;

    if byte_start == byte_end {
        record_interval_insert_hooks(&mut *host, buf_id, byte_start);
        return Ok(());
    }

    if super::editfns::inhibit_modification_hooks(host) {
        return Ok(());
    }

    let (lisp_start, lisp_end, hook_lists) = {
        let (edit, vars) = host.edit_and_vars();
        let buffers = &edit.buffers;
        let Some(buf) = buffers.get(buf_id) else {
            return Ok(());
        };
        let byte_range = EmacsByteRange::ordered(byte_start, byte_end);
        let lisp_start = buf
            .emacs_byte_pos_to_lisp_char_pos(byte_range.start())
            .as_i64();
        let lisp_end = buf
            .emacs_byte_pos_to_lisp_char_pos(byte_range.end())
            .as_i64();
        let mod_sym = modification_hooks_prop();
        let mut prev: Option<Value> = None;
        let mut hooks = Vec::new();
        let _ = buf.text_props_try_for_each_interval_in_emacs_byte_range(
            byte_range,
            |_range, plist| {
                // GNU `verify_interval_modification` reads `modification-hooks'
                // via `textget`, which resolves through a `category' symbol.
                let mh = lookup_text_property_from_plist_slice(vars, buffers, plist, mod_sym);
                if mh.is_nil() {
                    return Ok::<(), ()>(());
                }
                if let Some(p) = prev
                    && eq_value(&p, &mh)
                {
                    return Ok(());
                }
                prev = Some(mh);
                hooks.push(mh);
                Ok(())
            },
        );
        (lisp_start, lisp_end, hooks)
    };

    if !hook_lists.is_empty() {
        // Snapshot before the runner's watched specbind as well as hook Lisp.
        // Reuse the collected lists: a face-only interval requires no snapshot.
        before_hooks(&mut *host);
    }
    call_text_property_hook_lists(&mut *host, hook_lists, lisp_start, lisp_end)
}

fn record_interval_insert_hooks<H: EditHost>(
    host: &mut H,
    buf_id: BufferId,
    byte_pos: EmacsBytePos,
) {
    // With no text properties anywhere, no `insert-in-front-hooks' /
    // `insert-behind-hooks' can exist, so skip the per-insert property lookups
    // -- each of which does a byte->char conversion.  This is the hot path for
    // inserts into property-free buffers (byte-compilation output, batch work).
    // The hook fields were already reset to nil by the caller, so leaving them
    // is correct.
    if host
        .edit_and_vars()
        .0
        .buffers
        .get(buf_id)
        .is_none_or(|buf| buf.text_props_is_empty())
    {
        return;
    }
    let behind_sym = insert_behind_hooks_prop();
    let front_sym = insert_in_front_hooks_prop();

    let behind = {
        let (edit, _vars) = host.edit_and_vars();
        let Some(buf) = edit.buffers.get(buf_id) else {
            return;
        };
        let accessible = buf.accessible_emacs_byte_region();
        if byte_pos > accessible.start()
            && let Some(prev_len) = buf.char_before_emacs_byte_len(byte_pos)
        {
            let prev_byte = byte_pos.saturating_sub_len(prev_len);
            buf.text_props_get_property_at_emacs_byte_pos(prev_byte, behind_sym)
                .filter(|hooks| !hooks.is_nil())
        } else {
            None
        }
    };
    if let Some(hooks) = behind {
        host.edit_and_vars().0.interval_insert_behind_hooks = hooks;
    }

    let front = {
        let (edit, _vars) = host.edit_and_vars();
        let Some(buf) = edit.buffers.get(buf_id) else {
            return;
        };
        if byte_pos < buf.accessible_emacs_byte_region().end() {
            buf.text_props_get_property_at_emacs_byte_pos(byte_pos, front_sym)
                .filter(|hooks| !hooks.is_nil())
        } else {
            None
        }
    };
    if let Some(hooks) = front {
        host.edit_and_vars().0.interval_insert_in_front_hooks = hooks;
    }
}

/// GNU `report_interval_modification`: run insert text-property hooks after
/// insertion, passing the inserted character range.
pub(crate) fn report_interval_modification<H: EditHost>(
    host: &mut H,
    lisp_start: i64,
    lisp_end: i64,
) -> Result<(), Flow> {
    let (behind, front) = {
        let (edit, _vars) = host.edit_and_vars();
        (
            edit.interval_insert_behind_hooks,
            edit.interval_insert_in_front_hooks,
        )
    };
    if !behind.is_nil() {
        call_text_property_hook_lists(&mut *host, vec![behind], lisp_start, lisp_end)?;
    }
    if !front.is_nil() && !eq_value(&front, &behind) {
        call_text_property_hook_lists(&mut *host, vec![front], lisp_start, lisp_end)?;
    }
    Ok(())
}

/// (put-text-property BEG END PROP VAL &optional OBJECT)
///
/// `put-text-property` as registered: fixed arity 5, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a5` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_put_text_property_5<H: EditHost>(
    host: &mut H,
    start: Value,
    end: Value,
    property: Value,
    value: Value,
    object: Value,
) -> EvalResult {
    let args: [Value; 5] = [start, end, property, value, object];
    expect_min_args("put-text-property", &args, 4)?;
    expect_max_args("put-text-property", &args, 5)?;
    // GNU `add_text_properties_1` order: argument validation first
    // (`validate_interval_range`), then the has-all skip, and ONLY when some
    // interval will actually change does `modify_text_properties` run —
    // read-only verification and the modification hooks included. A no-op
    // put returns nil having done ONE early-exiting walk: no text-read-only
    // signal, no hooks, no undo entry, no apply walk.
    let change = buffer_property_range_for_args(&host.edit_and_vars().0.buffers, &args, 4)?;
    if let Some((buf_id, byte_range)) = change {
        let unchanged = host
            .edit_and_vars()
            .0
            .buffers
            .get(buf_id)
            .is_some_and(|buf| {
                let properties = [(args[2], args[3])];
                buf.text_props_range_has_all_properties_in_emacs_byte_range(byte_range, &properties)
            });
        if unchanged {
            return Ok(Value::NIL);
        }
        // GNU `add_text_properties_1` verifies read-only text once, inside
        // `modify_text_properties` -> `prepare_to_modify_buffer_1`; here that is
        // `with_buffer_property_change` -> `prepare_buffer_change`.
        // The range was validated above, so the interval work takes it directly
        // instead of re-parsing and re-validating the argument list.
        let prop = expect_property_key(&args[2])?;
        let val = args[3];
        with_buffer_property_change(host, buf_id, byte_range, &[prop, val], |buffers| {
            Ok(put_text_property_in_buffer_byte_range(
                buffers, buf_id, byte_range, prop, val,
            ))
        })
    } else {
        // Strings (and degenerate arg shapes): no buffer hooks, no buffer
        // read-only semantics — GNU's modify_text_properties is buffer-only.
        builtin_put_text_property_in_buffers(&mut host.edit_and_vars().0.buffers, &args)
    }
}

pub(crate) fn builtin_put_text_property_in_buffers(
    buffers: &mut BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("put-text-property", args, 4)?;
    expect_max_args("put-text-property", args, 5)?;
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    let prop = expect_property_key(&args[2])?;
    let val = args[3];

    if let Some(str_val) = is_string_object(args.get(4)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let Some(char_range) = validate_string_range(s, beg, end, args[0], args[1])? else {
            return Ok(Value::NIL);
        };
        // In place: GNU's `add_text_properties_1` mutates the string's own
        // interval tree. Copying it out, editing the copy and writing it back
        // made building a propertized string one run at a time O(runs^2).
        let len = string_char_len(s.schars());
        neovm_value::value::mutate_string_text_properties(str_val, |table| {
            table.put_property_for_object_char_len(char_range, len, prop, val);
        });
        return Ok(Value::NIL);
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(4))?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let Some(byte_range) = validate_buffer_property_range(buf, beg, end, args[0], args[1])? else {
        return Ok(Value::NIL);
    };
    Ok(put_text_property_in_buffer_byte_range(
        buffers, buf_id, byte_range, prop, val,
    ))
}

/// The buffer half of `put-text-property` on an already validated byte range:
/// apply the property and record the modification.
fn put_text_property_in_buffer_byte_range(
    buffers: &mut BufferManager,
    buf_id: BufferId,
    byte_range: EmacsByteRange,
    prop: Value,
    val: Value,
) -> Value {
    if buffers
        .put_buffer_text_property_in_emacs_byte_range(buf_id, byte_range, prop, val)
        .unwrap_or(false)
    {
        let _ = buffers.record_buffer_text_property_modification(buf_id, byte_range);
    }
    Value::NIL
}

/// (get-text-property POS PROP &optional OBJECT)
///
/// `get-text-property` as registered: fixed arity 3, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a3` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_get_text_property_3<H: EditHost>(
    host: &mut H,
    position: Value,
    prop: Value,
    object: Value,
) -> EvalResult {
    let args: [Value; 3] = [position, prop, object];
    let (edit, vars) = host.edit_and_vars();
    builtin_get_text_property_in_state(vars, &edit.buffers, &args)
}

#[doc(hidden)]
pub fn builtin_get_text_property_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("get-text-property", args, 2)?;
    expect_max_args("get-text-property", args, 3)?;
    let pos = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let prop = expect_property_key(&args[1])?;

    // GNU textprop.c:604 calls textget on the empty end-position plist;
    // intervals.c:1741 still supplies default-text-properties there. Route
    // full-end positions through the same resolver as ordinary characters.
    if let Some(str_val) = is_string_object(args.get(2)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let char_pos = validate_string_char_pos_raw(s, pos, args[0])?;
        if let Some(table) = borrow_string_text_properties_table_for_value(str_val) {
            return Ok(lookup_string_text_property(
                vars,
                buffers,
                table,
                char_pos.get(),
                prop,
            ));
        }
        return Ok(lookup_char_property_from_direct(
            vars,
            buffers,
            |_| None,
            prop,
            CharPropertyCarrier::Text,
        ));
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(2))?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let char_pos = validate_buffer_property_point_char_pos_raw(buf, pos, args[0])?;
    Ok(lookup_buffer_text_property_at_char_pos(
        vars,
        buffers,
        buf,
        char_pos,
        prop,
        BufferPropertyLookupDomain::Accessible,
    ))
}

fn buffer_overlay_property_at_byte_pos_with_known_presence<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::buffer::Buffer,
    byte_pos: EmacsBytePos,
    resolver: &CharPropertyResolver<'a>,
    window_id: Option<WindowId>,
) -> Option<(Value, Value)> {
    let priority_policy = OverlayPriorityPolicy::snapshot(vars, buffers, &buf.overlays);
    buffer_overlay_property_at_byte_pos_with_policy(
        vars,
        buffers,
        buf,
        byte_pos,
        resolver,
        &priority_policy,
        window_id,
    )
}

fn buffer_overlay_property_at_byte_pos_with_policy<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::buffer::Buffer,
    byte_pos: EmacsBytePos,
    resolver: &CharPropertyResolver<'a>,
    priority_policy: &OverlayPriorityPolicy<'a>,
    window_id: Option<WindowId>,
) -> Option<(Value, Value)> {
    let prop_of = |overlay: Value| {
        let plist = overlay.as_overlay_data().map_or(Value::NIL, |d| d.plist);
        Some(resolver.resolve_overlay_plist(plist))
    };
    let priority_resolution = match priority_policy {
        OverlayPriorityPolicy::UniformZero => {
            crate::buffer::overlay::OverlayPriorityResolution::UniformZero
        }
        OverlayPriorityPolicy::Resolved(priority_resolver) => {
            crate::buffer::overlay::OverlayPriorityResolution::Lookup(move |overlay: Value| {
                let plist = overlay.as_overlay_data().map_or(Value::NIL, |d| d.plist);
                Some(priority_resolver.resolve_overlay_plist(plist))
            })
        }
    };
    let window_filter = window_id.map(|wid| {
        let window_resolver = CharPropertyResolver::snapshot(
            vars,
            buffers,
            Value::from_sym_id(neovm_value::intern::WellKnown::Window.id()),
        );
        (wid.0, move |overlay: Value| {
            let plist = overlay.as_overlay_data().map_or(Value::NIL, |d| d.plist);
            Some(window_resolver.resolve_overlay_plist(plist))
        })
    });
    buf.overlays
        .property_winner_at_emacs_byte_pos_resolved(
            byte_pos,
            prop_of,
            priority_resolution,
            window_filter,
        )
        .map(|winner| (winner.value(), winner.overlay()))
}

#[doc(hidden)]
pub fn buffer_overlay_property_at_byte_pos<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::buffer::Buffer,
    byte_pos: usize,
    prop: Value,
    window_id: Option<WindowId>,
) -> Option<(Value, Value)> {
    if buf.overlays.is_empty() {
        return None;
    }
    let resolver = CharPropertyResolver::snapshot(vars, buffers, prop);
    if !resolver.may_exist_in_overlays(&buf.overlays) {
        return None;
    }
    buffer_overlay_property_at_byte_pos_with_known_presence(
        vars,
        buffers,
        buf,
        EmacsBytePos::new(byte_pos),
        &resolver,
        window_id,
    )
}

pub(crate) fn buffer_overlay_property_for_inserted_char_at_byte_pos<
    'a,
    Vars: EditVariableRead<'a>,
>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::buffer::Buffer,
    byte_pos: usize,
    prop: Value,
) -> Option<(Value, Value)> {
    if buf.overlays.is_empty() {
        return None;
    }
    let resolver = CharPropertyResolver::snapshot(vars, buffers, prop);
    if !resolver.may_exist_in_overlays(&buf.overlays) {
        return None;
    }
    // Every property this picker reads -- the one asked for and `priority' --
    // goes through `Foverlay_get', so an overlay carrying only a `category'
    // contributes that symbol's properties, as it does in GNU.
    let value_of = |overlay: Value, property: Value| {
        if eq_value(&property, &prop) {
            let plist = overlay.as_overlay_data().map_or(Value::NIL, |d| d.plist);
            Some(resolver.resolve_overlay_plist(plist))
        } else {
            Some(lookup_overlay_property(vars, buffers, overlay, property))
        }
    };
    let overlay_id = buf
        .overlays
        .highest_priority_overlay_for_inserted_emacs_byte_pos_with(
            EmacsBytePos::new(byte_pos),
            &prop,
            &value_of,
        )?;
    let value = value_of(overlay_id, prop).filter(|value| !value.is_nil())?;
    Some((value, overlay_id))
}

/// The direction from which GNU's `text_property_stickiness` inherits a
/// property. Naming all three integer return values makes every caller handle
/// the full decision at compile time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PropertyStickiness {
    FromFollowing,
    FromPreceding,
    Neither,
}

/// The buffer bounds used by one internal property lookup.
///
/// Lisp-visible property primitives validate against `BEGV..ZV`. GNU's
/// `get_local_map` is deliberately different: it clips while narrowed, then
/// temporarily widens, so both validation and stickiness use full `BEG..Z`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BufferPropertyLookupDomain {
    Accessible,
    FullBuffer,
}

impl BufferPropertyLookupDomain {
    fn beginning(self, buf: &Buffer) -> LispCharPos1 {
        match self {
            Self::Accessible => buf.point_min_lisp_char_pos(),
            Self::FullBuffer => buf.full_lisp_char_region().beg(),
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn contains(self, buf: &Buffer, pos: LispCharPos1) -> bool {
        match self {
            Self::Accessible => {
                buf.point_min_lisp_char_pos() <= pos && pos <= buf.point_max_lisp_char_pos()
            }
            Self::FullBuffer => buf.full_lisp_char_region().contains(pos),
        }
    }
}

pub(crate) fn buffer_pos_property_at_accessible_lisp_pos<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &Buffer,
    pos: i64,
    prop: Value,
) -> Result<Value, Flow> {
    buffer_pos_property_in_domain(
        vars,
        buffers,
        buf,
        pos,
        prop,
        BufferPropertyLookupDomain::Accessible,
    )
}

/// GNU `get_local_map` temporarily widens before calling
/// `Fget_pos_property`. This entry point exposes only that internal policy;
/// ordinary Lisp property primitives retain accessible-range validation.
#[doc(hidden)]
pub fn buffer_pos_property_at_full_lisp_pos<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &Buffer,
    pos: LispCharPos1,
    prop: Value,
) -> Result<Value, Flow> {
    debug_assert!(buf.full_lisp_char_region().contains(pos));
    buffer_pos_property_in_domain(
        vars,
        buffers,
        buf,
        pos.as_i64(),
        prop,
        BufferPropertyLookupDomain::FullBuffer,
    )
}

fn buffer_pos_property_in_domain<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &Buffer,
    pos: i64,
    prop: Value,
    domain: BufferPropertyLookupDomain,
) -> Result<Value, Flow> {
    let byte_pos = buf.lisp_pos_to_emacs_byte_pos(LispCharPos1::new(pos)).get();
    if let Some((value, _overlay_id)) =
        buffer_overlay_property_for_inserted_char_at_byte_pos(vars, buffers, buf, byte_pos, prop)
    {
        return Ok(value);
    }

    // GNU src/editfns.c:339-349. The lower-bound guard must use the selected
    // domain: after `get_local_map` widens, a value immediately before the old
    // BEGV can be inherited at the clipped position.
    match text_property_stickiness_in_domain(vars, buffers, buf, pos, prop, domain)? {
        PropertyStickiness::FromFollowing => Ok(text_property_value_at_char_pos(
            vars,
            buffers,
            buf,
            LispCharPos1::new(pos),
            prop,
            domain,
        )),
        PropertyStickiness::FromPreceding if pos > domain.beginning(buf).as_i64() => {
            Ok(text_property_value_at_char_pos(
                vars,
                buffers,
                buf,
                LispCharPos1::new(pos - 1),
                prop,
                domain,
            ))
        }
        PropertyStickiness::FromPreceding | PropertyStickiness::Neither => Ok(Value::NIL),
    }
}

/// GNU's `text_property_stickiness` (src/textprop.c:1901) validates each
/// delegated property read. The lookup domain makes the exceptional widened
/// caller explicit instead of weakening the Lisp-visible primitive.
fn text_property_stickiness_in_domain<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &Buffer,
    pos: i64,
    prop: Value,
    domain: BufferPropertyLookupDomain,
) -> Result<PropertyStickiness, Flow> {
    let ignore_previous_character = pos <= domain.beginning(buf).as_i64();
    let default_nonsticky =
        TextPropertyControlVariable::TextPropertyDefaultNonsticky.value_for_buffer(vars, buf);
    let mut rear_sticky = !(ignore_previous_character
        || default_nonsticky
            .and_then(|value| assq_cdr_eq(&value, prop))
            .is_some_and(|value| value.is_truthy()));

    if rear_sticky && !ignore_previous_character {
        let previous_props = get_text_property_at_validated_char_pos(
            vars,
            buffers,
            buf,
            pos - 1,
            StickinessProperty::RearNonsticky.value(),
            domain,
        )?;
        if rear_nonsticky_matches(previous_props, prop) {
            rear_sticky = false;
        }
    }

    let front_sticky = front_sticky_matches(
        get_text_property_at_validated_char_pos(
            vars,
            buffers,
            buf,
            pos,
            StickinessProperty::FrontSticky.value(),
            domain,
        )?,
        prop,
    );

    match (rear_sticky, front_sticky) {
        (true, false) => Ok(PropertyStickiness::FromPreceding),
        (false, true) => Ok(PropertyStickiness::FromFollowing),
        (false, false) => Ok(PropertyStickiness::Neither),
        (true, true) => {
            if ignore_previous_character
                || get_text_property_at_validated_char_pos(
                    vars,
                    buffers,
                    buf,
                    pos - 1,
                    prop,
                    domain,
                )?
                .is_nil()
            {
                Ok(PropertyStickiness::FromFollowing)
            } else {
                Ok(PropertyStickiness::FromPreceding)
            }
        }
    }
}

fn get_text_property_at_validated_char_pos<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &Buffer,
    pos: i64,
    prop: Value,
    domain: BufferPropertyLookupDomain,
) -> Result<Value, Flow> {
    let pos = LispCharPos1::new(pos);
    if !domain.contains(buf, pos) {
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![Value::fixnum(pos.as_i64()), Value::fixnum(pos.as_i64())],
        ));
    }
    Ok(text_property_value_at_char_pos(
        vars, buffers, buf, pos, prop, domain,
    ))
}

fn text_property_value_at_char_pos<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &Buffer,
    pos: LispCharPos1,
    prop: Value,
    domain: BufferPropertyLookupDomain,
) -> Value {
    lookup_buffer_text_property_at_char_pos(vars, buffers, buf, pos.to_char_pos(), prop, domain)
}

fn front_sticky_matches(value: Value, prop: Value) -> bool {
    value.is_t() || eq_member(&value, prop)
}

fn rear_nonsticky_matches(value: Value, prop: Value) -> bool {
    if value.is_nil() {
        return false;
    }
    if value.is_cons() {
        return eq_member(&value, prop);
    }
    true
}

fn assq_cdr_eq(list: &Value, prop: Value) -> Option<Value> {
    let mut cursor = *list;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        if entry.is_cons() && entry.cons_car().bits() == prop.bits() {
            return Some(entry.cons_cdr());
        }
        cursor = cursor.cons_cdr();
    }
    None
}

fn eq_member(list: &Value, prop: Value) -> bool {
    let mut cursor = *list;
    while cursor.is_cons() {
        if cursor.cons_car().bits() == prop.bits() {
            return true;
        }
        cursor = cursor.cons_cdr();
    }
    false
}

pub(crate) fn builtin_get_char_property_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    builtin_get_char_property_with_window_lookup(
        vars,
        buffers,
        |_| WindowBufferLookup::NotAvailable,
        args,
    )
}

/// Read a character property at a position already proven to be in the
/// buffer's full `BEG..Z` range, deliberately ignoring narrowing.
///
/// GNU's `get_local_map` temporarily widens the target buffer around its
/// `Fget_char_property` call (`src/intervals.c`).  Keeping that policy behind
/// a named internal entry point prevents ordinary Lisp property primitives
/// from accidentally losing their `BEGV..ZV` validation.
#[doc(hidden)]
pub fn buffer_char_property_at_full_lisp_pos<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    buf: &crate::buffer::buffer::Buffer,
    pos: LispCharPos1,
    prop: Value,
) -> Value {
    debug_assert!(buf.full_lisp_char_region().contains(pos));
    let char_pos = pos.to_char_pos();
    if !buf.overlays.is_empty() {
        let byte_pos = buf.lisp_pos_to_emacs_byte_pos(pos);
        if let Some((value, _overlay_id)) =
            buffer_overlay_property_at_byte_pos(vars, buffers, buf, byte_pos.get(), prop, None)
        {
            return value;
        }
    }
    lookup_buffer_text_property_at_char_pos(
        vars,
        buffers,
        buf,
        char_pos,
        prop,
        BufferPropertyLookupDomain::FullBuffer,
    )
}

/// Shared implementation of GNU `get_char_property_and_overlay`
/// (`src/textprop.c:619-715`) used by both `get-char-property` and
/// `get-char-property-and-overlay`.
///
/// Resolves a window `OBJECT` once to `(buf_id, Some(window_id))` so both the
/// window-filtered overlay scan and the text-property fallback read from
/// `(window-buffer object)` rather than re-resolving the raw window argument.
fn get_char_property_and_overlay_with_window_lookup<
    'a,
    Vars: EditVariableRead<'a>,
    F: Fn(WindowId) -> WindowBufferLookup,
>(
    fn_name: &'static str,
    vars: Vars,
    buffers: &BufferManager,
    window_lookup: F,
    args: &[Value],
) -> Result<(Value, Value), Flow> {
    expect_min_args(fn_name, args, 2)?;
    expect_max_args(fn_name, args, 3)?;
    let pos = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let prop = expect_property_key(&args[1])?;

    if is_string_object(args.get(2)).is_some() {
        let value = builtin_get_text_property_in_state(vars, buffers, args)?;
        return Ok((value, Value::NIL));
    }

    let (buf_id, window_id) =
        resolve_char_property_target_in_state(window_lookup, buffers, args.get(2))?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
    // Overlay-free buffer: no byte position is needed anywhere — validate in
    // chars and answer from the char-indexed interval tree directly (see
    // `validate_buffer_property_point_char_pos_raw`).
    if buf.overlays.is_empty() {
        let char_pos = validate_buffer_point_char_pos_raw(buf, pos, args[0])?;
        return Ok((
            lookup_buffer_text_property_at_char_pos(
                vars,
                buffers,
                buf,
                char_pos,
                prop,
                BufferPropertyLookupDomain::Accessible,
            ),
            Value::NIL,
        ));
    }
    let byte_pos = validate_buffer_point_emacs_byte_pos_raw(buf, pos, args[0])?;

    if let Some((value, overlay_val)) =
        buffer_overlay_property_at_byte_pos(vars, buffers, buf, byte_pos.get(), prop, window_id)
    {
        return Ok((value, overlay_val));
    }

    Ok((
        lookup_buffer_text_property_at_char_pos(
            vars,
            buffers,
            buf,
            validated_lisp_char_pos(pos).to_char_pos(),
            prop,
            BufferPropertyLookupDomain::Accessible,
        ),
        Value::NIL,
    ))
}

#[doc(hidden)]
pub fn builtin_get_char_property_with_window_lookup<
    'a,
    Vars: EditVariableRead<'a>,
    F: Fn(WindowId) -> WindowBufferLookup,
>(
    vars: Vars,
    buffers: &BufferManager,
    window_lookup: F,
    args: &[Value],
) -> EvalResult {
    get_char_property_and_overlay_with_window_lookup(
        "get-char-property",
        vars,
        buffers,
        window_lookup,
        args,
    )
    .map(|(value, _overlay)| value)
}

/// (add-text-properties BEG END PROPS &optional OBJECT)
/// `add-text-properties` as registered: fixed arity 4, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a4` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_add_text_properties_4<H: EditHost>(
    host: &mut H,
    start: Value,
    end: Value,
    properties: Value,
    object: Value,
) -> EvalResult {
    let args: [Value; 4] = [start, end, properties, object];
    expect_min_args("add-text-properties", &args, 3)?;
    expect_max_args("add-text-properties", &args, 4)?;
    // GNU `add_text_properties_1` (`src/textprop.c:1192-1194`) validates
    // `properties` and returns nil immediately when it is empty, BEFORE
    // validating `start` and `end`.
    let pairs_for_probe = plist_pairs(&args[2])?;
    if pairs_for_probe.is_empty() {
        return Ok(Value::NIL);
    }
    let change = buffer_property_range_for_args(&host.edit_and_vars().0.buffers, &args, 3)?;
    if let Some((buf_id, byte_range)) = change {
        let unchanged = host
            .edit_and_vars()
            .0
            .buffers
            .get(buf_id)
            .is_some_and(|buf| {
                buf.text_props_range_has_all_properties_in_emacs_byte_range(
                    byte_range,
                    &pairs_for_probe,
                )
            });
        if unchanged {
            return Ok(Value::NIL);
        }
        // Read-only text is verified once, inside `with_buffer_property_change`
        // (GNU `prepare_to_modify_buffer_1`).
        with_buffer_property_change(host, buf_id, byte_range, &args, |buffers| {
            builtin_add_text_properties_in_buffers(buffers, &args)
        })
    } else {
        builtin_add_text_properties_in_buffers(&mut host.edit_and_vars().0.buffers, &args)
    }
}

pub(crate) fn builtin_add_text_properties_in_buffers(
    buffers: &mut BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("add-text-properties", args, 3)?;
    expect_max_args("add-text-properties", args, 4)?;
    let pairs = plist_pairs(&args[2])?;
    if pairs.is_empty() {
        return Ok(Value::NIL);
    }
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;

    if let Some(str_val) = is_string_object(args.get(3)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let Some(char_range) = validate_string_range(s, beg, end, args[0], args[1])? else {
            return Ok(Value::NIL);
        };
        let len = string_char_len(s.schars());
        let any_changed = neovm_value::value::mutate_string_text_properties(str_val, |table| {
            table.apply_property_plist_for_object_char_len(
                char_range,
                len,
                &pairs,
                PropertyPlistApplication::AddProperties,
            )
        })
        .unwrap_or(false);
        return Ok(if any_changed { Value::T } else { Value::NIL });
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(3))?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let Some(byte_range) = validate_buffer_property_range(buf, beg, end, args[0], args[1])? else {
        return Ok(Value::NIL);
    };
    let any_changed = buffers
        .apply_buffer_text_property_plist_in_emacs_byte_range(
            buf_id,
            byte_range,
            &pairs,
            PropertyPlistApplication::AddProperties,
        )
        .unwrap_or(false);
    if any_changed {
        let _ = buffers.record_buffer_text_property_modification(buf_id, byte_range);
    }
    Ok(if any_changed { Value::T } else { Value::NIL })
}

fn is_anonymous_face_plist(v: &Value) -> bool {
    // GNU treats a cons whose car is a keyword as an anonymous face plist
    // (e.g. (:foreground "red")), not a list of faces.
    v.is_cons() && v.cons_car().is_bare_keyword()
}

fn improper_list_tail(list: Value) -> Value {
    let mut tail = list;
    let mut tortoise = list;
    let mut step = 0u64;
    while tail.is_cons() {
        tail = tail.cons_cdr();
        step += 1;
        if step.is_multiple_of(2) {
            if tortoise.is_cons() {
                tortoise = tortoise.cons_cdr();
            }
            if tortoise.bits() == tail.bits() {
                return list;
            }
        }
    }
    tail
}

fn merge_face_property(
    existing: Option<Value>,
    new_face: Value,
    append: bool,
) -> Result<Value, Flow> {
    let Some(existing_value) = existing else {
        return Ok(new_face);
    };
    if existing_value.is_nil() {
        return Ok(new_face);
    }
    if eq_value(&existing_value, &new_face) {
        return Ok(existing_value);
    }

    if existing_value.is_cons() && !is_anonymous_face_plist(&existing_value) {
        if append {
            if let Some(mut items) = list_to_vec(&existing_value) {
                items.push(new_face);
                return Ok(Value::list(items));
            }
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), improper_list_tail(existing_value)],
            ));
        }
        return Ok(Value::cons(new_face, existing_value));
    }

    Ok(if append {
        Value::list(vec![existing_value, new_face])
    } else {
        Value::list(vec![new_face, existing_value])
    })
}

/// `(add-face-text-property START END FACE &optional APPENDP OBJECT)`
#[doc(hidden)]
pub fn builtin_add_face_text_property<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_min_args("add-face-text-property", &args, 3)?;
    expect_max_args("add-face-text-property", &args, 5)?;
    // GNU backs this with the same `add_text_properties_1` (textprop.c:1368):
    // the has-all skip precedes `modify_text_properties`, so a no-op add
    // (every interval's `face` already eq the new value) does no read-only
    // verification, hooks, undo entry, or apply walk.
    let change = buffer_property_range_for_args(&host.edit_and_vars().0.buffers, &args, 4)?;
    if let Some((buf_id, byte_range)) = change {
        let new_face = args[2];
        let unchanged = host
            .edit_and_vars()
            .0
            .buffers
            .get(buf_id)
            .is_some_and(|buf| {
                buf.text_props_range_has_all_properties_in_emacs_byte_range(
                    byte_range,
                    &[(face_prop(), new_face)],
                )
            });
        if unchanged {
            return Ok(Value::NIL);
        }
        // Read-only text is verified once, inside `with_buffer_property_change`
        // (GNU `prepare_to_modify_buffer_1`).
        let rooted = [
            args[0],
            args[1],
            args[2],
            args.get(3).copied().unwrap_or(Value::NIL),
            args.get(4).copied().unwrap_or(Value::NIL),
        ];
        with_buffer_property_change(host, buf_id, byte_range, &rooted, |buffers| {
            builtin_add_face_text_property_in_buffers(buffers, args)
        })
    } else {
        builtin_add_face_text_property_in_buffers(&mut host.edit_and_vars().0.buffers, args)
    }
}

pub(crate) fn builtin_add_face_text_property_in_buffers(
    buffers: &mut BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("add-face-text-property", &args, 3)?;
    expect_max_args("add-face-text-property", &args, 5)?;
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    let new_face = args[2];
    let append = args.get(3).is_some_and(|v| v.is_truthy());

    let object = args.get(4);

    if let Some(str_val) = is_string_object(object) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let Some(char_range) = validate_string_range(s, beg, end, args[0], args[1])? else {
            return Ok(Value::NIL);
        };
        let char_beg = char_range.start().get();
        let char_end = char_range.end().get();
        let mut table = get_string_text_properties_table_for_value(str_val).unwrap_or_default();
        // GNU iterates intervals in [beg, end); per interval, fetch its existing
        // face value and merge. Walk the range segment-by-segment, each walk
        // bounded by END: unbounded, it ran on to the next real change past
        // END (O(string) per segment on a uniform tail).
        let mut seg_start = char_beg;
        while seg_start < char_end {
            let seg_end = match table.next_property_change_after_char_pos_before(
                string_char_pos(seg_start),
                CharPos0::new(char_end),
            ) {
                Some(p) if p.get() > seg_start && p.get() < char_end => p.get(),
                _ => char_end,
            };
            let existing = table.get_property_at_char_pos(string_char_pos(seg_start), face_prop());
            let merged = merge_face_property(existing, new_face, append)?;
            table.put_property_for_object_char_len(
                CharRange::new(CharPos0::new(seg_start), CharPos0::new(seg_end)),
                string_char_len(s.schars()),
                face_prop(),
                merged,
            );
            seg_start = seg_end;
        }
        save_string_props_for_value(str_val, table);
        return Ok(Value::NIL);
    }

    let buf_id = match object {
        None => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_nil() => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_buffer() => v
            .as_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("Invalid buffer")])),
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("buffer-or-string-p"), *other],
        )),
    }?;

    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
    let Some(byte_range) = validate_buffer_property_range(buf, beg, end, args[0], args[1])? else {
        return Ok(Value::NIL);
    };
    // GNU iterates intervals in [beg, end); per interval, fetch its existing
    // face value and merge. Walk the range segment-by-segment, each walk
    // bounded by END (see the string path above), to preserve any
    // heterogeneous face properties already present.
    let mut segments: Vec<(EmacsByteRange, Value)> = Vec::new();
    let byte_end_pos = byte_range.end();
    let end_char = buf.emacs_byte_pos_to_char_pos_clamped(byte_end_pos);
    let mut seg_start = byte_range.start();
    while seg_start < byte_end_pos {
        let seg_end =
            match buf.text_props_next_change_after_emacs_byte_pos_before(seg_start, end_char) {
                Some(p) if p > seg_start && p < byte_end_pos => p,
                _ => byte_end_pos,
            };
        let existing = buf.text_props_get_property_at_emacs_byte_pos(seg_start, face_prop());
        let merged = merge_face_property(existing, new_face, append)?;
        segments.push((EmacsByteRange::new(seg_start, seg_end), merged));
        seg_start = seg_end;
    }
    let mut any_changed = false;
    for (byte_range, merged) in segments {
        if buffers
            .put_buffer_text_property_in_emacs_byte_range(buf_id, byte_range, face_prop(), merged)
            .unwrap_or(false)
        {
            any_changed = true;
        }
    }
    if any_changed {
        let _ = buffers.record_buffer_text_property_modification(buf_id, byte_range);
    }
    Ok(Value::NIL)
}

/// (remove-text-properties BEG END PROPS &optional OBJECT)
#[doc(hidden)]
pub fn builtin_remove_text_properties<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_min_args("remove-text-properties", &args, 3)?;
    expect_max_args("remove-text-properties", &args, 4)?;
    {
        let (edit, vars) = host.edit_and_vars();
        verify_property_change_read_only(vars, &edit.buffers, &args, 3)?;
    }
    let names_for_probe = plist_names_for_remove(args[2]);
    let change = {
        let (edit, _vars) = host.edit_and_vars();
        buffer_property_range_for_args(&edit.buffers, &args, 3)?.and_then(|(buf_id, byte_range)| {
            let buf = edit.buffers.get(buf_id)?;
            buf.text_props_range_has_any_property_named_in_emacs_byte_range(
                byte_range,
                &names_for_probe,
            )
            .then_some((buf_id, byte_range))
        })
    };
    match change {
        Some((buf_id, byte_range)) => {
            with_buffer_property_change(host, buf_id, byte_range, args, |buffers| {
                builtin_remove_text_properties_in_buffers(buffers, args)
            })
        }
        None => {
            builtin_remove_text_properties_in_buffers(&mut host.edit_and_vars().0.buffers, args)
        }
    }
}

pub(crate) fn builtin_remove_text_properties_in_buffers(
    buffers: &mut BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("remove-text-properties", &args, 3)?;
    expect_max_args("remove-text-properties", &args, 4)?;
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    let names = plist_names_for_remove(args[2]);

    if let Some(str_val) = is_string_object(args.get(3)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let Some(char_range) = validate_string_range(s, beg, end, args[0], args[1])? else {
            return Ok(Value::NIL);
        };
        if names.is_empty() || !string_has_text_property_interval_tree(str_val) {
            return Ok(Value::NIL);
        }
        let any_removed = neovm_value::value::mutate_string_text_properties(str_val, |table| {
            table.remove_properties_in_char_range(char_range, &names)
        })
        .unwrap_or(false);
        return Ok(if any_removed { Value::T } else { Value::NIL });
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(3))?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let Some(byte_range) = validate_buffer_property_range(buf, beg, end, args[0], args[1])? else {
        return Ok(Value::NIL);
    };
    // GNU Fremove_text_properties first looks for an interval in the range
    // that holds one of the names and returns nil, tree untouched, when there
    // is none -- the common case for `syntax-propertize`'s per-chunk
    // `(remove-text-properties start end '(syntax-table nil syntax-multiline
    // nil))` in a buffer where those properties are rare. Avoid the removal
    // walk entirely when the range holds none of the requested names.
    let present = buffers.get(buf_id).is_some_and(|buf| {
        buf.text_props_range_has_any_property_named_in_emacs_byte_range(byte_range, &names)
    });
    if !present {
        return Ok(Value::NIL);
    }
    // One interval walk (and one undo-run walk) for every name together,
    // like `remove-list-of-text-properties`; GNU's `remove_properties`
    // strips all of PROPERTIES from each interval in a single pass.
    let any_removed = buffers
        .remove_buffer_text_properties_in_emacs_byte_range(buf_id, byte_range, &names)
        .unwrap_or(false);
    if any_removed {
        let _ = buffers.record_buffer_text_property_modification(buf_id, byte_range);
    }
    Ok(if any_removed { Value::T } else { Value::NIL })
}

/// (set-text-properties BEG END PROPS &optional OBJECT)
#[doc(hidden)]
pub fn builtin_set_text_properties<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_min_args("set-text-properties", &args, 3)?;
    expect_max_args("set-text-properties", &args, 4)?;
    {
        let (edit, vars) = host.edit_and_vars();
        verify_property_change_read_only(vars, &edit.buffers, &args, 3)?;
    }
    let pairs_for_probe = if args[2].is_nil() {
        Vec::new()
    } else {
        plist_pairs(&args[2])?
    };
    let change = {
        let (edit, _vars) = host.edit_and_vars();
        buffer_property_range_for_args(&edit.buffers, &args, 3)?.and_then(|(buf_id, byte_range)| {
            let buf = edit.buffers.get(buf_id)?;
            (!pairs_for_probe.is_empty() || buf.text_props_tree_present())
                .then_some((buf_id, byte_range))
        })
    };
    match change {
        Some((buf_id, byte_range)) => {
            let rooted = [
                args[0],
                args[1],
                args[2],
                args.get(3).copied().unwrap_or(Value::NIL),
            ];
            with_buffer_property_change(host, buf_id, byte_range, &rooted, |buffers| {
                builtin_set_text_properties_in_buffers(buffers, args)
            })
        }
        None => builtin_set_text_properties_in_buffers(&mut host.edit_and_vars().0.buffers, args),
    }
}

#[doc(hidden)]
pub fn builtin_set_text_properties_in_buffers(
    buffers: &mut BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("set-text-properties", &args, 3)?;
    expect_max_args("set-text-properties", &args, 4)?;
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    // set-text-properties accepts nil for PROPS (= remove all)
    let pairs = if args[2].is_nil() {
        Vec::new()
    } else {
        plist_pairs(&args[2])?
    };

    if let Some(str_val) = is_string_object(args.get(3)) {
        return StringTextPropertyTarget::try_from(str_val)?.replace_at_positions(
            (beg, end),
            [args[0], args[1]],
            pairs,
        );
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(3))?;
    let byte_range = {
        let buf = buffers
            .get(buf_id)
            .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
        let Some(byte_range) = validate_buffer_property_range(buf, beg, end, args[0], args[1])?
        else {
            return Ok(Value::NIL);
        };
        // GNU `set_text_properties` returns nil without `modify_text_properties`
        // when PROPERTIES is nil and `validate_interval_range` is null
        // (`src/textprop.c`, emacs-31.1). Null means no interval tree, an
        // empty range, or no accessible text. A tree anywhere, including an
        // all-nil one, still modifies. Empty ranges already returned above.
        if pairs.is_empty() && !buf.text_props_tree_present() {
            return Ok(Value::NIL);
        }
        byte_range
    };
    let _ = buffers.set_buffer_text_properties_in_emacs_byte_range(buf_id, byte_range, pairs);
    let _ = buffers.record_buffer_text_property_modification(buf_id, byte_range);
    Ok(Value::T)
}

/// A validated string target for native property replacement and the reader.
/// Carries no shared cache; mutations obey the owning Lisp mutator's heap rules.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct StringTextPropertyTarget {
    value: Value,
    _mutator: std::marker::PhantomData<*const ()>,
}

impl TryFrom<Value> for StringTextPropertyTarget {
    type Error = Flow;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        if value.is_string() {
            Ok(Self {
                value,
                _mutator: std::marker::PhantomData,
            })
        } else {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), value],
            ))
        }
    }
}

impl StringTextPropertyTarget {
    /// Match GNU src/textprop.c:1404-1424: validate the plist, then endpoints.
    #[doc(hidden)]
    pub fn set_properties(self, begin: Value, end: Value, plist: Value) -> EvalResult {
        let pairs = plist_pairs(&plist)?;
        let positions = (
            expect_integer_or_marker(&begin)?,
            expect_integer_or_marker(&end)?,
        );
        self.replace_at_positions(positions, [begin, end], pairs)
    }

    fn replace_at_positions(
        self,
        (beg, end): (i64, i64),
        original: [Value; 2],
        pairs: Vec<(Value, Value)>,
    ) -> EvalResult {
        let str_val = self.value;
        let s = str_val.as_lisp_string().ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), str_val],
            )
        })?;
        let full_string = beg == 0 && end == s.schars() as i64;
        let had_intervals = string_has_text_property_interval_tree(str_val);
        let Some(char_range) = validate_string_range(s, beg, end, original[0], original[1])? else {
            return Ok(Value::NIL);
        };
        if pairs.is_empty() && !had_intervals {
            return Ok(Value::NIL);
        }
        if pairs.is_empty() && full_string {
            clear_string_text_properties_for_value(str_val);
            return Ok(Value::T);
        }
        let len = string_char_len(s.schars());
        neovm_value::value::mutate_string_text_properties(str_val, |table| {
            table.set_properties_for_object_char_len(char_range, len, pairs);
        });
        Ok(Value::T)
    }
}

/// (remove-list-of-text-properties BEG END LIST &optional OBJECT)
///
/// `remove-list-of-text-properties` as registered: fixed arity 4, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a4` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_remove_list_of_text_properties_4<H: EditHost>(
    host: &mut H,
    start: Value,
    end: Value,
    list_of_properties: Value,
    object: Value,
) -> EvalResult {
    let args: [Value; 4] = [start, end, list_of_properties, object];
    expect_min_args("remove-list-of-text-properties", &args, 3)?;
    expect_max_args("remove-list-of-text-properties", &args, 4)?;
    {
        let (edit, vars) = host.edit_and_vars();
        verify_property_change_read_only(vars, &edit.buffers, &args, 3)?;
    }
    let names_for_probe = list_names_for_remove(args[2]);
    let change = {
        let (edit, _vars) = host.edit_and_vars();
        buffer_property_range_for_args(&edit.buffers, &args, 3)?.and_then(|(buf_id, byte_range)| {
            let buf = edit.buffers.get(buf_id)?;
            buf.text_props_range_has_any_property_named_in_emacs_byte_range(
                byte_range,
                &names_for_probe,
            )
            .then_some((buf_id, byte_range))
        })
    };
    match change {
        Some((buf_id, byte_range)) => {
            with_buffer_property_change(host, buf_id, byte_range, &args, |buffers| {
                builtin_remove_list_of_text_properties_in_buffers(buffers, &args)
            })
        }
        None => builtin_remove_list_of_text_properties_in_buffers(
            &mut host.edit_and_vars().0.buffers,
            &args,
        ),
    }
}

pub(crate) fn builtin_remove_list_of_text_properties_in_buffers(
    buffers: &mut BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("remove-list-of-text-properties", args, 3)?;
    expect_max_args("remove-list-of-text-properties", args, 4)?;
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    let names = list_names_for_remove(args[2]);

    if let Some(str_val) = is_string_object(args.get(3)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let Some(char_range) = validate_string_range(s, beg, end, args[0], args[1])? else {
            return Ok(Value::NIL);
        };
        if names.is_empty() || !string_has_text_property_interval_tree(str_val) {
            return Ok(Value::NIL);
        }
        let changed = neovm_value::value::mutate_string_text_properties(str_val, |table| {
            table.remove_properties_in_char_range(char_range, &names)
        })
        .unwrap_or(false);
        return Ok(if changed { Value::T } else { Value::NIL });
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(3))?;
    let byte_range = {
        let buf = buffers
            .get(buf_id)
            .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
        let Some(range) = validate_buffer_property_range(buf, beg, end, args[0], args[1])? else {
            return Ok(Value::NIL);
        };
        range
    };

    // One char-converted interval walk answers "does any of the names
    // occur in the range" for every name at once. The per-name byte
    // cursor walk this replaces paid two byte<->char conversions plus two
    // tree queries PER interval boundary PER name — font-lock unfontify
    // (`face`+`font-lock-face` over a freshly fontified region) made it
    // the single hottest path in a kill/yank loop.
    let changed = buffers.get(buf_id).is_some_and(|buf| {
        buf.text_props_range_has_any_property_named_in_emacs_byte_range(byte_range, &names)
    });
    if !changed {
        // GNU Fremove_list_of_text_properties: no interval in the range holds
        // any of the names, so return nil without starting the removal walk.
        return Ok(Value::NIL);
    }
    let _ = buffers.remove_buffer_text_properties_in_emacs_byte_range(buf_id, byte_range, &names);
    let _ = buffers.record_buffer_text_property_modification(buf_id, byte_range);
    Ok(Value::T)
}

/// (text-properties-at POS &optional OBJECT)
///
/// `text-properties-at` as registered: fixed arity 2, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a2` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_text_properties_at_2<H: EditHost>(
    host: &mut H,
    position: Value,
    object: Value,
) -> EvalResult {
    let args: [Value; 2] = [position, object];
    builtin_text_properties_at_in_buffers(&host.edit_and_vars().0.buffers, &args)
}

#[doc(hidden)]
pub fn builtin_text_properties_at_in_buffers(
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("text-properties-at", args, 1)?;
    expect_max_args("text-properties-at", args, 2)?;
    let pos = expect_integer_or_marker_in_buffers(buffers, &args[0])?;

    if let Some(str_val) = is_string_object(args.get(1)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let char_pos = validate_string_char_pos_raw(s, pos, args[0])?;
        if char_pos.get() == s.schars() {
            return Ok(Value::NIL);
        }
        if let Some(table) = borrow_string_text_properties_table_for_value(str_val) {
            return Ok(table.expose_properties_plist_at_char_pos(char_pos));
        }
        return Ok(Value::NIL);
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(1))?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let byte_pos = validate_buffer_property_point_emacs_byte_pos_raw(buf, pos, args[0])?;
    if buf.accessible_emacs_byte_region().range().is_empty()
        || byte_pos == buffer_end_emacs_byte_pos(buf)
    {
        return Ok(Value::NIL);
    }
    Ok(buf.expose_text_properties_plist_at_emacs_byte_pos(byte_pos))
}

/// (next-single-property-change POS PROP &optional OBJECT LIMIT)
///
/// `next-single-property-change` as registered: fixed arity 4, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a4` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_next_single_property_change_4<H: EditHost>(
    host: &mut H,
    position: Value,
    prop: Value,
    object: Value,
    limit: Value,
) -> EvalResult {
    let args: [Value; 4] = [position, prop, object, limit];
    let (edit, vars) = host.edit_and_vars();
    builtin_next_single_property_change_in_state(vars, &edit.buffers, &args)
}

#[doc(hidden)]
pub fn builtin_next_single_property_change_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("next-single-property-change", args, 2)?;
    expect_max_args("next-single-property-change", args, 4)?;
    let pos = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let prop = expect_property_key(&args[1])?;
    let limit = match args.get(3) {
        Some(v) if !v.is_nil() => Some(expect_integer_or_marker_in_buffers(buffers, v)?),
        _ => None,
    };
    // GNU `Fnext_single_property_change`: `here_val = textget (i->plist,
    // prop)`, then `next = next_interval (i)` while `EQ (textget (next->plist,
    // prop), here_val)`.  One `textget` snapshot serves the whole walk
    // (`char-property-alias-alist` / `default-text-properties` read once, not
    // per interval), the intervals are walked in tree order without a
    // per-step descent, and positions are converted once at the ends.
    let resolver = CharPropertyResolver::snapshot(vars, buffers, prop);
    if let Some(str_val) = is_string_object(args.get(2)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let empty_table;
        let table = match borrow_string_text_properties_table_for_value(str_val) {
            Some(table) => table,
            None => {
                empty_table = TextPropertyTable::new();
                &empty_table
            }
        };
        let char_pos = validate_string_char_pos_raw(s, pos, args[0])?;
        let len = CharPos0::new(s.schars());
        let outcome = walk_single_property_change(
            &resolver,
            char_pos,
            len,
            limit,
            |pos| string_char_to_elisp_pos(s, pos),
            |pos, f| table.for_each_interval_from_char_pos(pos, f),
        );
        return Ok(outcome.into_value(limit));
    }
    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(2))?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
    let byte_pos = validate_buffer_property_point_emacs_byte_pos_raw(buf, pos, args[0])?;
    let char_pos = buf.emacs_byte_pos_to_char_pos_clamped(byte_pos);
    let buf_end = buf.emacs_byte_pos_to_char_pos_clamped(buf.accessible_emacs_byte_region().end());
    let outcome = walk_single_property_change(
        &resolver,
        char_pos,
        buf_end,
        limit,
        |pos| pos.to_lisp().as_i64(),
        |pos, f| buf.text_props_for_each_interval_from_char_pos(pos, f),
    );
    Ok(outcome.into_value(limit))
}

/// Immutable fontification-only policy. This selects a scan implementation,
/// never a retained proof or permission to skip a queried position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum FontificationBoundaryMode {
    Off,
    On,
}

static_assertions::assert_impl_all!(FontificationBoundaryMode: Send, Sync);

/// Keep raw and resolved outcomes distinct for refusal tests. UseGeneric
/// means the original argument-level validation/path must still execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
#[doc(hidden)]
pub enum FontificationBoundaryAdmission {
    UseGeneric,
    Raw(LispCharPos1),
    Resolved(LispCharPos1),
}

/// A current-call raw scan, or refusal to replace the canonical effective
/// character-property path. `Raw(None)` proves the entire requested span is
/// nonnil; no Lisp value, interval cursor or proof escapes this query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
#[doc(hidden)]
pub enum FontificationScanAdmission {
    UseGeneric,
    Raw(Option<LispCharPos1>),
}

/// Native fontification point read with the public getter's current-buffer
/// semantics, but no argument vector or growing char/byte position cache.
/// No Lisp runs while the borrowed resolver and buffer are live.
#[doc(hidden)]
pub fn fontified_property_at_position_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    position: LispCharPos1,
) -> EvalResult {
    let buffer_id = resolve_text_property_buffer_id_in_buffers(buffers, None)?;
    let buffer = buffers
        .get(buffer_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
    let char_pos = validate_buffer_point_char_pos_raw(
        buffer,
        position.as_i64(),
        Value::fixnum(position.as_i64()),
    )?;
    let fontified = Value::symbol(&FONTIFIED_PROPERTY);
    if !buffer.overlays().is_empty() {
        let byte_pos = buffer.char_pos_to_emacs_byte_pos_clamped_no_alloc(char_pos);
        if let Some((value, _)) = buffer_overlay_property_at_byte_pos(
            vars,
            buffers,
            buffer,
            byte_pos.get(),
            fontified,
            None,
        ) {
            return Ok(value);
        }
    }
    Ok(lookup_buffer_text_property_at_char_pos(
        vars,
        buffers,
        buffer,
        char_pos,
        fontified,
        BufferPropertyLookupDomain::Accessible,
    ))
}

/// Refused/off native admission uses the same resolved interval walk as the
/// property builtin, without its char/byte round trip. END remains a fixnum
/// LIMIT: it may be stale or outside current narrowing, exactly as for the
/// original next-single-property-change request.
#[doc(hidden)]
pub fn resolved_fontified_property_boundary_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    position: LispCharPos1,
    end: LispCharPos1,
) -> EvalResult {
    let buffer_id = resolve_text_property_buffer_id_in_buffers(buffers, None)?;
    let buffer = buffers
        .get(buffer_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
    let resolver = CharPropertyResolver::snapshot(vars, buffers, Value::symbol("fontified"));
    Ok(walk_buffer_single_property_change(
        &resolver,
        buffer,
        position.as_i64(),
        Value::fixnum(position.as_i64()),
        Some(end.as_i64()),
    )?
    .into_value(Some(end.as_i64())))
}

/// Find the first unfontified character with one seated interval walk when
/// raw plists are the complete effective property source. Refuse stale bounds
/// before any clamping; the canonical caller owns unusual validation/errors.
/// This immutable query runs no Lisp/GC and retains nothing across callbacks.
#[inline]
#[doc(hidden)]
pub fn first_unfontified_position_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    position: LispCharPos1,
    end: LispCharPos1,
    mode: FontificationBoundaryMode,
) -> FontificationScanAdmission {
    if mode == FontificationBoundaryMode::Off {
        return FontificationScanAdmission::UseGeneric;
    }
    let Some(buffer) = buffers.current_buffer() else {
        return FontificationScanAdmission::UseGeneric;
    };
    if position < buffer.point_min_lisp_char_pos()
        || position >= end
        || end > buffer.point_max_lisp_char_pos()
    {
        return FontificationScanAdmission::UseGeneric;
    }
    let fontified = Value::symbol(&FONTIFIED_PROPERTY);
    let category = Value::from_sym_id(category_sym_id());
    // GNU `get_char_property_and_overlay` (`src/textprop.c:647-679`) ignores
    // any overlay where `Foverlay_get (ov, Qfontified)` returns nil, and
    // `lookup_char_property` (`src/intervals.c:1712-1744`) reads only direct
    // `fontified`, `category`, and `char-property-alias-alist` keys (never
    // `default-text-properties`) on overlays. When no overlay carries
    // `fontified` or `category` and `resolver.supports_presence_coalescing()`
    // guarantees no aliases/defaults, overlays cannot affect `fontified`.
    if buffer.overlays().may_contain_property(fontified)
        || buffer.overlays().may_contain_property(category)
    {
        return FontificationScanAdmission::UseGeneric;
    }
    let resolver = CharPropertyResolver::snapshot(vars, buffers, fontified);
    if !resolver.supports_presence_coalescing()
        || buffer.text_props_property_name_presence(category)
            != crate::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
    {
        return FontificationScanAdmission::UseGeneric;
    }
    let range = CharRange::new(position.to_char_pos(), end.to_char_pos());
    if buffer.is_verified_fontified_in_char_range(range) {
        return FontificationScanAdmission::Raw(None);
    }
    #[cfg(any(test, feature = "test-support"))]
    FONTIFICATION_RAW_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let first = buffer.text_props_first_char_pos_where_in_char_range(range, |plist| {
        plist_get_value(plist, fontified)
            .unwrap_or(Value::NIL)
            .is_nil()
    });
    match first {
        None => buffer.record_verified_fontified_char_range(range),
        Some(pos) if pos > range.start() => {
            buffer.record_verified_fontified_char_range(CharRange::new(range.start(), pos));
        }
        Some(_) => {}
    }
    FontificationScanAdmission::Raw(first.map(CharPos0::to_lisp))
}

#[cfg(any(test, feature = "test-support"))]
static FONTIFICATION_RAW_SCANS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn take_fontification_raw_scans() -> usize {
    FONTIFICATION_RAW_SCANS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// Exact bounded fontification request over the current buffer. No Lisp or
/// GC runs while the resolver/Buffer borrows are live. Each call snapshots
/// control variables exactly once; a refused raw proof feeds that SAME
/// resolver to the generic buffer walker instead of taking another snapshot.
/// No witness is stored, shared or carried across a callback or retry.
#[inline]
#[doc(hidden)]
pub fn next_fontified_property_boundary_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    position: LispCharPos1,
    end: LispCharPos1,
    mode: FontificationBoundaryMode,
) -> Result<FontificationBoundaryAdmission, Flow> {
    match mode {
        FontificationBoundaryMode::Off => return Ok(FontificationBoundaryAdmission::UseGeneric),
        FontificationBoundaryMode::On => {}
    }
    let position = position.as_i64();
    let end = end.as_i64();
    let Some(buffer) = buffers.current_buffer() else {
        return Ok(FontificationBoundaryAdmission::UseGeneric);
    };
    // A callback may have changed restrictions since ensure captured END.
    // Refuse BEFORE snapshotting: the original builtin owns these unusual
    // argument/validation semantics, and will still snapshot only once.
    if position < buffer.point_min_lisp_char_pos().as_i64()
        || position >= end
        || end > buffer.point_max_lisp_char_pos().as_i64()
    {
        return Ok(FontificationBoundaryAdmission::UseGeneric);
    }
    let fontified = Value::symbol(&FONTIFIED_PROPERTY);
    let resolver = CharPropertyResolver::snapshot(vars, buffers, fontified);
    if resolver.supports_presence_coalescing()
        && buffer.text_props_property_name_presence(Value::from_sym_id(category_sym_id()))
            == crate::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
    {
        // Identical to syntax::parse_cache's raw-resolution proof. The raw
        // walker uses the actual END: its soft stop at END is exactly the
        // LIMIT answer this caller requires, not a new fontification stop.
        let position = LispCharPos1::new(position).to_char_pos();
        let end = LispCharPos1::new(end);
        let next = buffer
            .text_props_next_single_change_after_char_pos_bounded(
                position,
                fontified,
                end.to_char_pos(),
            )
            .map(CharPos0::to_lisp)
            .unwrap_or(end);
        return Ok(FontificationBoundaryAdmission::Raw(LispCharPos1::new(
            next.as_i64().min(end.as_i64()),
        )));
    }

    let outcome = walk_buffer_single_property_change(
        &resolver,
        buffer,
        position,
        Value::fixnum(position),
        Some(end),
    )?;
    let next = match outcome {
        SinglePropertyWalk::ChangedAt(next) => next,
        SinglePropertyWalk::Exhausted => end,
    };
    Ok(FontificationBoundaryAdmission::Resolved(LispCharPos1::new(
        next,
    )))
}

/// Private fontification adapter to the existing resolved scan algorithm.
/// The public builtin keeps its original adapter/closure type so sharing a
/// monomorph does not introduce a second native scan frame on public queries.
#[inline(always)]
fn walk_buffer_single_property_change(
    resolver: &CharPropertyResolver<'_>,
    buffer: &Buffer,
    position: i64,
    position_arg: Value,
    limit: Option<i64>,
) -> Result<SinglePropertyWalk, Flow> {
    let char_pos = validate_buffer_property_point_char_pos_raw(buffer, position, position_arg)?;
    let buffer_end = buffer.point_max_char_pos();
    Ok(walk_single_property_change(
        resolver,
        char_pos,
        buffer_end,
        limit,
        |pos| pos.to_lisp().as_i64(),
        |pos, f| buffer.text_props_for_each_interval_from_char_pos(pos, f),
    ))
}

/// Where a forward single-property walk stopped.
enum SinglePropertyWalk {
    /// The property changed at this Lisp position.
    ChangedAt(i64),
    /// The walk reached LIMIT (or the object's end / the last interval)
    /// without a change: LIMIT if given, else nil.
    Exhausted,
}

impl SinglePropertyWalk {
    fn into_value(self, limit: Option<i64>) -> Value {
        match self {
            Self::ChangedAt(pos) => Value::fixnum(pos),
            Self::Exhausted => limit.map(Value::fixnum).unwrap_or(Value::NIL),
        }
    }
}

/// The shared walk of `next-single-property-change` over a string's or a
/// buffer's intervals (char positions; `to_elisp` renders one for Lisp).
///
/// The first interval seeds `here_val`; every later interval's START is a
/// boundary: reaching LIMIT or `object_end` there ends the walk, otherwise
/// its resolved value is compared with `eq`.  Text past the last interval has
/// no node but still holds the nil plist GNU's trailing interval would, so it
/// is compared once as a virtual interval starting at the last end.
fn walk_single_property_change<T, W>(
    resolver: &CharPropertyResolver<'_>,
    start_pos: CharPos0,
    object_end: CharPos0,
    limit: Option<i64>,
    to_elisp: T,
    walk: W,
) -> SinglePropertyWalk
where
    T: Fn(CharPos0) -> i64,
    W: FnOnce(CharPos0, &mut dyn FnMut(CharPos0, CharPos0, BorrowedIntervalPlist<'_>) -> bool),
{
    let resolve = |plist: Option<BorrowedIntervalPlist<'_>>| {
        match plist {
            Some(plist) => resolver.resolve_borrowed_interval_plist(plist),
            None => resolver.resolve_interval_properties(DirectCharProperties::default(), |_| None),
        }
        .unwrap_or(Value::NIL)
    };
    let mut here_val: Option<Value> = None;
    let mut last_end = start_pos;
    let mut outcome: Option<SinglePropertyWalk> = None;
    // Compare the interval starting at `start` against `here_val`; `Some`
    // ends the walk.
    let step = |start: CharPos0,
                plist: Option<BorrowedIntervalPlist<'_>>,
                here_val: Value|
     -> Option<SinglePropertyWalk> {
        let lisp_pos = to_elisp(start);
        if limit.is_some_and(|lim| lisp_pos >= lim) || start >= object_end {
            return Some(SinglePropertyWalk::Exhausted);
        }
        (!eq_value(&here_val, &resolve(plist))).then_some(SinglePropertyWalk::ChangedAt(lisp_pos))
    };
    walk(start_pos, &mut |start, end, plist| {
        last_end = end;
        match here_val {
            None => {
                here_val = Some(resolve(Some(plist)));
                true
            }
            Some(current) => match step(start, Some(plist), current) {
                Some(result) => {
                    outcome = Some(result);
                    false
                }
                None => true,
            },
        }
    });
    if let Some(outcome) = outcome {
        return outcome;
    }
    match here_val {
        Some(current) if last_end < object_end => {
            step(last_end, None, current).unwrap_or(SinglePropertyWalk::Exhausted)
        }
        _ => SinglePropertyWalk::Exhausted,
    }
}

/// Byte position of the character immediately preceding `byte_pos`.
///
/// GNU's `previous-single-property-change` inspects the property of the
/// character *before* a position/boundary using a one-*character* step
/// (`position - 1`, since GNU works in character positions).  In a multibyte
/// buffer that character can be several bytes back, so a one-*byte* decrement
/// would land mid-character and trip the Emacs-char-boundary assertion in
/// `emacs_byte_pos_to_char_pos`.  `byte_pos` must already be a character
/// boundary (validated points and interval boundaries always are).
#[doc(hidden)]
pub fn emacs_byte_pos_of_preceding_char(buf: &Buffer, byte_pos: EmacsBytePos) -> EmacsBytePos {
    if byte_pos <= EmacsBytePos::ZERO {
        return EmacsBytePos::ZERO;
    }
    let char_pos = buf.emacs_byte_pos_to_char_pos_clamped(byte_pos);
    let prev_char = char_pos.saturating_sub_len(CharLen::new(1));
    EmacsBytePos::new(buffer_char_to_byte_pos(buf, prev_char))
}

/// (previous-single-property-change POS PROP &optional OBJECT LIMIT)
///
/// `previous-single-property-change` as registered: fixed arity 4, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a4` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_previous_single_property_change_4<H: EditHost>(
    host: &mut H,
    position: Value,
    prop: Value,
    object: Value,
    limit: Value,
) -> EvalResult {
    let args: [Value; 4] = [position, prop, object, limit];
    let (edit, vars) = host.edit_and_vars();
    builtin_previous_single_property_change_in_state(vars, &edit.buffers, &args)
}

pub(crate) fn builtin_previous_single_property_change_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("previous-single-property-change", args, 2)?;
    expect_max_args("previous-single-property-change", args, 4)?;
    let pos = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let prop = expect_property_key(&args[1])?;

    if let Some(str_val) = is_string_object(args.get(2)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let empty_table;
        let table = match borrow_string_text_properties_table_for_value(str_val) {
            Some(table) => table,
            None => {
                empty_table = TextPropertyTable::new();
                &empty_table
            }
        };
        let char_pos = validate_string_char_pos_raw(s, pos, args[0])?;
        let (limit_pos, limit_val) = match args.get(3) {
            Some(v) if !v.is_nil() => {
                let lim_int = expect_integer_or_marker_in_buffers(buffers, v)?;
                (Some(lim_int), Some(lim_int))
            }
            _ => (None, None),
        };
        let ref_char = char_pos.saturating_sub_len(CharLen::new(1));
        let current_val = lookup_string_text_property(vars, buffers, &table, ref_char.get(), prop);
        let mut cursor = char_pos;
        while let Some(prev) = table.previous_interval_boundary_before_char_pos(cursor) {
            if let Some(lim) = limit_pos
                && (prev.get() as i64) <= lim
            {
                return Ok(match limit_val {
                    Some(lv) => Value::fixnum(lv),
                    None => Value::NIL,
                });
            }
            let check = prev.saturating_sub_len(CharLen::new(1));
            let new_val = lookup_string_text_property(vars, buffers, &table, check.get(), prop);
            let changed = !eq_value(&current_val, &new_val);
            if changed {
                return Ok(Value::fixnum(string_char_to_elisp_pos(s, prev)));
            }
            if prev == CharPos0::ZERO {
                break;
            }
            cursor = if prev < cursor {
                prev
            } else {
                prev.saturating_sub_len(CharLen::new(1))
            };
        }
        return Ok(match limit_val {
            Some(lv) => Value::fixnum(lv),
            None => Value::NIL,
        });
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(2))?;

    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let byte_pos = validate_buffer_property_point_emacs_byte_pos_raw(buf, pos, args[0])?;
    let (limit_pos, limit_val) = match args.get(3) {
        Some(v) if !v.is_nil() => {
            let lim_int = expect_integer_or_marker_in_buffers(buffers, v)?;
            (Some(lim_int), Some(lim_int))
        }
        _ => (Some(buf.point_min_lisp_char_pos().as_i64()), None),
    };

    let ref_byte = emacs_byte_pos_of_preceding_char(buf, byte_pos);
    let current_val = lookup_buffer_text_property(vars, buffers, buf, ref_byte.get(), prop);
    let mut cursor = byte_pos;

    while let Some(prev) = buf.text_props_previous_interval_boundary_before_emacs_byte_pos(cursor) {
        if let Some(lim) = limit_pos
            && byte_to_elisp_pos(buf, prev) <= lim
        {
            return Ok(match limit_val {
                Some(lv) => Value::fixnum(lv),
                None => Value::NIL,
            });
        }
        let check = emacs_byte_pos_of_preceding_char(buf, prev);
        let new_val = lookup_buffer_text_property(vars, buffers, buf, check.get(), prop);
        let changed = !eq_value(&current_val, &new_val);
        if changed {
            return Ok(Value::fixnum(byte_to_elisp_pos(buf, prev)));
        }
        if prev == EmacsBytePos::ZERO {
            break;
        }
        cursor = if prev < cursor {
            prev
        } else {
            emacs_byte_pos_of_preceding_char(buf, prev)
        };
    }

    Ok(match limit_val {
        Some(lv) => Value::fixnum(lv),
        None => Value::NIL,
    })
}

/// (next-property-change POS &optional OBJECT LIMIT)
#[doc(hidden)]
pub fn builtin_next_property_change<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    builtin_next_property_change_in_buffers(&host.edit_and_vars().0.buffers, args)
}

#[doc(hidden)]
pub fn builtin_next_property_change_in_buffers(
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("next-property-change", &args, 1)?;
    expect_max_args("next-property-change", &args, 3)?;
    let pos = expect_integer_or_marker_in_buffers(buffers, &args[0])?;

    if let Some(str_val) = is_string_object(args.get(1)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let empty_table;
        let table = match borrow_string_text_properties_table_for_value(str_val) {
            Some(table) => table,
            None => {
                empty_table = TextPropertyTable::new();
                &empty_table
            }
        };
        let char_pos = validate_string_char_pos_raw(s, pos, args[0])?;
        let limit_arg = args.get(2);
        if limit_arg.is_some_and(|v| v.is_t()) {
            let next = table
                .next_interval_boundary_after_char_pos(char_pos)
                .map(|pos| pos.get())
                .unwrap_or_else(|| s.schars());
            return Ok(Value::fixnum(next as i64));
        }
        let (limit_pos, limit_val) = match limit_arg {
            Some(v) if !v.is_nil() => {
                let lim_int = expect_integer_or_marker_in_buffers(buffers, v)?;
                (Some(lim_int), Some(Value::fixnum(lim_int)))
            }
            _ => (None, None),
        };
        let str_char_len = s.schars();
        // GNU walks intervals only up to LIMIT (or the end): a change there
        // or beyond answers LIMIT, so the walk stops at the bound.
        let bound = limit_pos.map_or(str_char_len, |lim| (lim.max(0) as usize).min(str_char_len));
        return match table
            .next_property_change_after_char_pos_before(char_pos, CharPos0::new(bound))
        {
            Some(next) => {
                let next = next.get();
                if let Some(lim) = limit_pos
                    && (next as i64) >= lim
                {
                    return Ok(limit_val.unwrap_or(Value::NIL));
                }
                // If the change is at or past the end of the string, treat as no change
                if next >= str_char_len {
                    return Ok(limit_val.unwrap_or(Value::NIL));
                }
                Ok(Value::fixnum(string_char_to_elisp_pos(
                    s,
                    string_char_pos(next),
                )))
            }
            None => Ok(limit_val.unwrap_or(Value::NIL)),
        };
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(1))?;
    let limit_arg = args.get(2);

    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let byte_pos = validate_buffer_property_point_emacs_byte_pos_raw(buf, pos, args[0])?;
    if limit_arg.is_some_and(|v| v.is_t()) {
        let next = buf
            .text_props_next_interval_boundary_after_emacs_byte_pos(byte_pos)
            .unwrap_or_else(|| buf.accessible_emacs_byte_region().end());
        return Ok(Value::fixnum(byte_to_elisp_pos(buf, next)));
    }
    let (limit_pos, limit_val) = match limit_arg {
        Some(v) if !v.is_nil() => {
            let lim_int = expect_integer_or_marker_in_buffers(buffers, v)?;
            (Some(lim_int), Some(Value::fixnum(lim_int)))
        }
        _ => (None, None),
    };
    let buf_end = buf.accessible_emacs_byte_region().end();
    // GNU `Fnext_property_change' stops its interval walk at LIMIT (or ZV);
    // an unbounded walk made a limited call on a long uniform run O(buffer).
    let zv_char = buf.point_max_char_pos().get();
    let bound = limit_pos.map_or(zv_char, |lim| ((lim - 1).max(0) as usize).min(zv_char));

    match buf.text_props_next_change_after_emacs_byte_pos_before(byte_pos, CharPos0::new(bound)) {
        Some(next) => {
            if let Some(lim) = limit_pos
                && byte_to_elisp_pos(buf, next) >= lim
            {
                return Ok(limit_val.unwrap_or(Value::NIL));
            }
            // If the change is at or past buffer end, treat as no change
            if next >= buf_end {
                return Ok(limit_val.unwrap_or(Value::NIL));
            }
            Ok(Value::fixnum(byte_to_elisp_pos(buf, next)))
        }
        None => Ok(limit_val.unwrap_or(Value::NIL)),
    }
}

/// (text-property-any BEG END PROP VAL &optional OBJECT)
#[doc(hidden)]
pub fn builtin_text_property_any<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    let (edit, vars) = host.edit_and_vars();
    builtin_text_property_any_in_state(vars, &edit.buffers, args)
}

pub(crate) fn builtin_text_property_any_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("text-property-any", &args, 4)?;
    expect_max_args("text-property-any", &args, 5)?;
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    let prop = expect_property_key(&args[2])?;
    let val = &args[3];

    if let Some(str_val) = is_string_object(args.get(4)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let Some(char_range) = validate_string_range(s, beg, end, args[0], args[1])? else {
            return Ok(Value::NIL);
        };
        let char_beg = char_range.start().get();
        let char_end = char_range.end().get();
        let Some(table) = get_string_text_properties_interval_table_for_value(str_val) else {
            return Ok(if val.is_nil() {
                if char_beg < char_end {
                    Value::fixnum(string_char_to_elisp_pos(s, string_char_pos(char_beg)))
                } else {
                    Value::NIL
                }
            } else {
                Value::NIL
            });
        };
        if val.is_nil() {
            let mut cursor = char_beg;
            while cursor < char_end {
                let found = lookup_string_text_property(vars, buffers, &table, cursor, prop);
                if found.is_nil() {
                    return Ok(Value::fixnum(string_char_to_elisp_pos(
                        s,
                        string_char_pos(cursor),
                    )));
                }
                match table.next_interval_boundary_after_char_pos(string_char_pos(cursor)) {
                    Some(next) if next.get() <= char_end => cursor = next.get(),
                    _ => break,
                }
            }
            return Ok(Value::NIL);
        }
        let mut cursor = char_beg;
        while cursor < char_end {
            let found = lookup_string_text_property(vars, buffers, &table, cursor, prop);
            if eq_value(&found, val) {
                return Ok(Value::fixnum(string_char_to_elisp_pos(
                    s,
                    string_char_pos(cursor),
                )));
            }
            match table.next_interval_boundary_after_char_pos(string_char_pos(cursor)) {
                Some(next) if next.get() > cursor && next.get() <= char_end => cursor = next.get(),
                _ => break,
            }
        }
        return Ok(Value::NIL);
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(4))?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let Some(byte_range) =
        validate_buffer_property_emacs_byte_range(buf, beg, end, args[0], args[1])?
    else {
        return Ok(Value::NIL);
    };
    let byte_beg = byte_range.start();
    let byte_end = byte_range.end();

    if buf.text_props_is_empty() {
        return Ok(if val.is_nil() {
            if byte_beg < byte_end {
                Value::fixnum(byte_to_elisp_pos(buf, byte_beg))
            } else {
                Value::NIL
            }
        } else {
            Value::NIL
        });
    }

    // GNU textprop.c:Ftext_property_any seats one interval walk, then
    // resolves each interval plist before stepping to its successor. Reuse
    // that immutable scan so value and boundary queries do not independently
    // locate the same byte position on every iteration.
    let first = buf.text_props_first_char_pos_where_in_emacs_byte_range(byte_range, |plist| {
        let found = lookup_char_property_from_direct(
            vars,
            buffers,
            |name| {
                // Match get-text-property and the neighboring NOT-ALL scan,
                // including names added through a live interval plist.
                if buf.text_props_property_name_presence(name)
                    == crate::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
                {
                    None
                } else {
                    plist_get_value(plist, name)
                }
            },
            prop,
            CharPropertyCarrier::Text,
        );
        eq_value(&found, val)
    });
    Ok(first.map_or(Value::NIL, |pos| Value::fixnum(pos.to_lisp().as_i64())))
}

/// (text-property-not-all BEG END PROP VAL &optional OBJECT)
///
/// `text-property-not-all` as registered: fixed arity 5, called straight off the bytecode
/// stack like GNU `funcall_subr`'s `a5` case (absent optionals arrive as nil).
#[doc(hidden)]
pub fn builtin_text_property_not_all_5<H: EditHost>(
    host: &mut H,
    start: Value,
    end: Value,
    property: Value,
    value: Value,
    object: Value,
) -> EvalResult {
    let args: [Value; 5] = [start, end, property, value, object];
    let (edit, vars) = host.edit_and_vars();
    builtin_text_property_not_all_in_state(vars, &edit.buffers, &args)
}

pub(crate) fn builtin_text_property_not_all_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("text-property-not-all", args, 4)?;
    expect_max_args("text-property-not-all", args, 5)?;
    let beg = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let end = expect_integer_or_marker_in_buffers(buffers, &args[1])?;
    let prop = expect_property_key(&args[2])?;
    let val = &args[3];

    if let Some(str_val) = is_string_object(args.get(4)) {
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let Some(char_range) = validate_string_range(s, beg, end, args[0], args[1])? else {
            return Ok(Value::NIL);
        };
        let char_beg = char_range.start().get();
        let char_end = char_range.end().get();
        let Some(table) = get_string_text_properties_interval_table_for_value(str_val) else {
            return Ok(if val.is_nil() {
                Value::NIL
            } else if char_beg < char_end {
                Value::fixnum(string_char_to_elisp_pos(s, string_char_pos(char_beg)))
            } else {
                Value::NIL
            });
        };
        let mut cursor = char_beg;
        while cursor < char_end {
            let found = lookup_string_text_property(vars, buffers, &table, cursor, prop);
            let matches = eq_value(&found, val);
            if !matches {
                return Ok(Value::fixnum(string_char_to_elisp_pos(
                    s,
                    string_char_pos(cursor),
                )));
            }
            match table.next_property_change_after_char_pos(string_char_pos(cursor)) {
                Some(next) if next.get() > cursor && next.get() < char_end => cursor = next.get(),
                _ => break,
            }
        }
        return Ok(Value::NIL);
    }

    let buf_id = resolve_text_property_buffer_id_in_buffers(buffers, args.get(4))?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let Some(byte_range) =
        validate_buffer_property_emacs_byte_range(buf, beg, end, args[0], args[1])?
    else {
        return Ok(Value::NIL);
    };
    let byte_beg = byte_range.start();
    let byte_end = byte_range.end();

    if buf.text_props_is_empty() {
        return Ok(if val.is_nil() {
            Value::NIL
        } else if byte_beg < byte_end {
            Value::fixnum(byte_to_elisp_pos(buf, byte_beg))
        } else {
            Value::NIL
        });
    }

    // GNU's walk: one descent, then each interval's plist resolved as
    // `textget` resolves it (aliases, `category`, `default-text-properties`).
    // Asking the table for the value at each property change instead cost a
    // byte->char conversion, a descent and a change search per interval.
    let first = buf.text_props_first_char_pos_where_in_emacs_byte_range(byte_range, |plist| {
        let found = lookup_char_property_from_direct(
            vars,
            buffers,
            // The reads `get-text-property` and `text-property-any` make: a
            // name the table's presence set has never seen answers nil there
            // (`lookup_buffer_text_property_at_emacs_byte_pos`), so it must
            // here too, or the not-all/any pair could disagree about one
            // interval and a scan loop over them never advance.
            |name| {
                if buf.text_props_property_name_presence(name)
                    == crate::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
                {
                    None
                } else {
                    plist_get_value(plist, name)
                }
            },
            prop,
            CharPropertyCarrier::Text,
        );
        !eq_value(&found, val)
    });
    Ok(first.map_or(Value::NIL, |pos| Value::fixnum(pos.to_lisp().as_i64())))
}

#[doc(hidden)]
pub fn builtin_get_char_property_and_overlay_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    builtin_get_char_property_and_overlay_with_window_lookup(
        vars,
        buffers,
        |_| WindowBufferLookup::NotAvailable,
        args,
    )
}

#[doc(hidden)]
pub fn builtin_get_char_property_and_overlay_with_window_lookup<
    'a,
    Vars: EditVariableRead<'a>,
    F: Fn(WindowId) -> WindowBufferLookup,
>(
    vars: Vars,
    buffers: &BufferManager,
    window_lookup: F,
    args: &[Value],
) -> EvalResult {
    let (value, overlay) = get_char_property_and_overlay_with_window_lookup(
        "get-char-property-and-overlay",
        vars,
        buffers,
        window_lookup,
        args,
    )?;
    Ok(Value::cons(value, overlay))
}

/// (get-display-property POSITION SPEC &optional OBJECT PROPERTIES)
#[doc(hidden)]
pub fn builtin_get_display_property<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    let (edit, vars) = host.edit_and_vars();
    builtin_get_display_property_in_state(vars, &edit.buffers, args)
}

pub(crate) fn builtin_get_display_property_in_state<'a, Vars: EditVariableRead<'a>>(
    vars: Vars,
    buffers: &BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("get-display-property", &args, 2)?;
    expect_max_args("get-display-property", &args, 4)?;
    // GNU xdisp.c:5877 `Fget_display_property`: PROPERTIES non-nil is
    // searched directly; nil falls back to the `display' text property at
    // POSITION -- Fget_text_property, so overlays are never consulted.
    let properties = match args.get(3) {
        Some(&properties) if !properties.is_nil() => {
            if !properties.is_cons() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("listp"), properties],
                ));
            }
            properties
        }
        _ => builtin_get_text_property_in_state(
            vars,
            buffers,
            &[
                args[0],
                display_prop(),
                args.get(2).copied().unwrap_or(Value::NIL),
            ],
        )?,
    };
    Ok(find_display_property(properties, args[1]))
}

/// GNU `find_display_property` (xdisp.c:5707): fetch SPEC (the car of a
/// display specification, e.g. `height') from a `display' property value.
///
/// A specification must name its value: its cdr has to be a cons, so `(height)'
/// and `(height . 2.0)' never match. A two-element specification yields its
/// value; a longer one yields the whole value list.
fn find_display_property(disp: Value, spec: Value) -> Value {
    let spec_value = |elem: Value| -> Option<Value> {
        if !elem.is_cons() {
            return None;
        }
        let rest = elem.cons_cdr();
        if !rest.is_cons() || !eq_value(&elem.cons_car(), &spec) {
            return None;
        }
        Some(if rest.cons_cdr().is_nil() {
            rest.cons_car()
        } else {
            rest
        })
    };
    if disp.is_nil() {
        return Value::NIL;
    }
    if let Some(items) = disp.as_vector_data() {
        return items.iter().find_map(spec_value).unwrap_or(Value::NIL);
    }
    if disp.is_cons() && disp.cons_car().is_cons() {
        let mut cursor = disp;
        while cursor.is_cons() {
            if let Some(value) = spec_value(cursor.cons_car()) {
                return value;
            }
            // GNU only follows a proper spine: a dotted tail ends the walk.
            cursor = cursor.cons_cdr();
        }
        return Value::NIL;
    }
    spec_value(disp).unwrap_or(Value::NIL)
}

// ===========================================================================
// Overlay builtins
// ===========================================================================

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// (remove-overlays &optional BEG END NAME VAL)
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_remove_overlays<H: EditHost>(host: &mut H, args: &[Value]) -> EvalResult {
    expect_max_args("remove-overlays", &args, 4)?;
    let buf_id = {
        let (edit, _vars) = host.edit_and_vars();
        edit.buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?
    };

    let (start_pos, end_pos) = {
        let (edit, _vars) = host.edit_and_vars();
        let buf = edit
            .buffers
            .get(buf_id)
            .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
        let start = if args.is_empty() || args[0].is_nil() {
            buf.point_min_emacs_byte_pos()
        } else {
            elisp_pos_to_byte_clipped_full(
                buf,
                LispCharPos1::new(expect_int_in_buffers(&edit.buffers, &args[0])?),
            )
        };
        let end = if args.len() < 2 || args[1].is_nil() {
            buf.point_max_emacs_byte_pos()
        } else {
            elisp_pos_to_byte_clipped_full(
                buf,
                LispCharPos1::new(expect_int_in_buffers(&edit.buffers, &args[1])?),
            )
        };
        (start, end)
    };

    // The tail mutates overlays and makes no further host calls, so one phase
    // stays open to the end of the function.
    let (edit, _vars) = host.edit_and_vars();
    let buf = edit
        .buffers
        .get_mut(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    let filter_name = if args.len() >= 3 && !args[2].is_nil() {
        Some(expect_property_key(&args[2])?)
    } else {
        None
    };

    let filter_val = if args.len() >= 4 && !args[3].is_nil() {
        Some(args[3])
    } else {
        None
    };

    // Collect overlay ids in range, as GNU's `remove-overlays` (subr.el) does with
    // `overlays-in`: an empty overlay at END counts only at the end of the whole buffer.
    let ids = buf.overlays.overlays_in_accessible_emacs_byte_range(
        EmacsByteRange::new(start_pos, end_pos),
        buf.total_emacs_byte_end_pos(),
    );

    // Filter and delete.
    for overlay in ids {
        let should_delete = match (&filter_name, &filter_val) {
            (Some(name), Some(val)) => buf
                .overlays
                .overlay_get(overlay, name)
                .is_some_and(|v| equal_value(&v, val, 0)),
            (Some(name), None) => buf.overlays.overlay_get(overlay, name).is_some(),
            _ => true,
        };
        if should_delete {
            buf.overlays.delete_overlay(overlay);
        }
    }

    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn builtin_get_pos_property_impl<
    'a,
    Vars: EditVariableRead<'a>,
    F: Fn(WindowId) -> WindowBufferLookup,
>(
    vars: Vars,
    _dynamic: &[OrderedRuntimeBindingMap],
    window_lookup: F,
    buffers: &crate::buffer::BufferManager,
    args: &[Value],
) -> EvalResult {
    expect_min_args("get-pos-property", args, 2)?;
    expect_max_args("get-pos-property", args, 3)?;
    let pos = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let prop = expect_property_key(&args[1])?;

    // GNU editfns.c:285-296 `Fget_pos_property`:
    //   if (NILP (object)) XSETBUFFER (object, current_buffer);
    //   else if (WINDOWP (object)) object = XWINDOW (object)->contents;
    //   if (!BUFFERP (object)) return Fget_text_property (position, prop, object);
    //
    // In particular:
    // - A live leaf window resolves to its buffer (overlays + stickiness).
    // - A dead window has `contents = Qnil`, which is `!BUFFERP` and falls
    //   through to `Fget_text_property (pos, prop, nil)` on `current_buffer`
    //   (text properties only, ignoring overlays and stickiness).
    // - An internal container window has `contents = first_child`, which falls
    //   through to `Fget_text_property` (`buffer-or-string-p`).
    // - Strings and other non-buffers delegate directly to `Fget_text_property`
    //   (preserving string bounds checks and `default-text-properties`).
    let buf_id = match args.get(2) {
        None => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?,
        Some(v) if v.is_nil() => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?,
        Some(v) if v.is_buffer() => v
            .as_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("Invalid buffer")]))?,
        Some(v) if v.is_window() => {
            let wid = WindowId(v.as_window_id().expect("window value has an id"));
            match window_lookup(wid) {
                WindowBufferLookup::Buffer(buffer_id) => buffer_id,
                WindowBufferLookup::Missing => {
                    return builtin_get_text_property_in_state(
                        vars,
                        buffers,
                        &[Value::fixnum(pos), prop, Value::NIL],
                    );
                }
                WindowBufferLookup::Internal(child) => {
                    return builtin_get_text_property_in_state(
                        vars,
                        buffers,
                        &[Value::fixnum(pos), prop, Value::make_window(child.0)],
                    );
                }
                WindowBufferLookup::NotAvailable => {
                    return builtin_get_text_property_in_state(
                        vars,
                        buffers,
                        &[Value::fixnum(pos), prop, *v],
                    );
                }
            }
        }
        Some(other) => {
            return builtin_get_text_property_in_state(
                vars,
                buffers,
                &[Value::fixnum(pos), prop, *other],
            );
        }
    };

    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    buffer_pos_property_at_accessible_lisp_pos(vars, buffers, buf, pos, prop)
}

pub(crate) fn inherited_text_properties_for_inserted_range_in_state<
    'a,
    Vars: EditVariableRead<'a>,
>(
    vars: Vars,
    _dynamic: &[OrderedRuntimeBindingMap],
    buffers: &crate::buffer::BufferManager,
    buf: &crate::buffer::Buffer,
    insert_start: usize,
    insert_len: usize,
    mode: SymbolMode,
) -> Vec<(Value, Value)> {
    if buf.text_props_is_empty() {
        return Vec::new();
    }
    let obarray = vars.obarray();
    let insert_start_char = buf.emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(insert_start));
    let left_props = if insert_start_char > buf.point_min_char_pos() {
        // GNU intervals are indexed by character positions (`PT`), not raw
        // bytes. Step to the previous character boundary before consulting
        // the left neighbor; `insert_start - 1` can land inside an Emacs
        // multibyte/non-Unicode storage sequence.
        let left_byte = buf.char_pos_to_emacs_byte_pos_clamped(
            insert_start_char.saturating_sub_len(CharLen::new(1)),
        );
        buf.text_props_get_properties_ordered_at_emacs_byte_pos(left_byte)
    } else {
        Vec::new()
    };
    let right_pos = insert_start.saturating_add(insert_len);
    let right_char = buf
        .emacs_byte_pos_to_char_pos_clamped(EmacsBytePos::new(right_pos))
        .get();
    let right_props = if right_char < buf.point_max_char_pos().get() {
        let right_byte = buf.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(right_char));
        buf.text_props_get_properties_ordered_at_emacs_byte_pos(right_byte)
    } else {
        Vec::new()
    };
    if left_props.is_empty() && right_props.is_empty() {
        return Vec::new();
    }

    let key_identity = |key: Value| {
        key.as_symbol_id(mode)
            .map(Value::from_sym_id)
            .unwrap_or(key)
    };
    let left_map: HashMap<Value, Value> = left_props
        .iter()
        .map(|(key, value)| (key_identity(*key), *value))
        .collect();
    let right_map: HashMap<Value, Value> = right_props
        .iter()
        .map(|(key, value)| (key_identity(*key), *value))
        .collect();
    // GNU `adjust_intervals_for_insertion` reads stickiness with `textget`,
    // not direct plist lookup.  In particular, text buttons carry
    // `rear-nonsticky t` on their category symbol rather than on every
    // interval.  Resolve these meta-properties through the same effective
    // text-property path used by GNU before deciding what padding inherits.
    let effective_stickiness = |props: &[(Value, Value)], property: StickinessProperty| {
        lookup_text_property_from_plist_slice(vars, buffers, props, property.value())
    };
    let left_front = effective_stickiness(&left_props, StickinessProperty::FrontSticky);
    let left_rear = effective_stickiness(&left_props, StickinessProperty::RearNonsticky);
    let right_front = effective_stickiness(&right_props, StickinessProperty::FrontSticky);
    let right_rear = effective_stickiness(&right_props, StickinessProperty::RearNonsticky);
    let default_nonsticky =
        TextPropertyControlVariable::TextPropertyDefaultNonsticky.value_for_buffer(vars, buf);

    // GNU `adjust_intervals_for_insertion` (src/intervals.c): inserting into the
    // MIDDLE of a single uniform interval extends that interval, so the inserted
    // text inherits its full plist verbatim -- including the front-sticky /
    // rear-nonsticky meta entries -- rather than the between-intervals sticky
    // merge below. This only applies strictly interior (both neighbors present,
    // never at point-min/point-max) and when the two neighbors carry the same
    // property set (our proxy for "one interval", since neomacs coalesces equal
    // adjacent intervals). A real property that is rear-nonsticky (by value or
    // by `text-property-default-nonsticky`) forces a split, so fall through to
    // the merge in that case.
    if !left_props.is_empty()
        && !right_props.is_empty()
        && left_map.len() == right_map.len()
        && left_map.iter().all(|(key, value)| {
            right_map.get(key).is_some_and(|right| {
                eq_value_swp(value, right, matches!(mode, SymbolMode::Positioned))
            })
        })
    {
        let forces_split = left_props.iter().any(|(name, _)| {
            if eq_value_swp(
                name,
                &StickinessProperty::FrontSticky.value(),
                matches!(mode, SymbolMode::Positioned),
            ) || eq_value_swp(
                name,
                &StickinessProperty::RearNonsticky.value(),
                matches!(mode, SymbolMode::Positioned),
            ) {
                return false;
            }
            let default_rear_nonsticky = default_nonsticky
                .as_ref()
                .and_then(|value| assq_cdr(value, *name, mode))
                .is_some_and(|v| v.is_truthy());
            matches_rear_nonsticky(left_rear, *name, mode) || default_rear_nonsticky
        });
        if !forces_split {
            return left_props.clone();
        }
    }

    let mut merged_props = Vec::new();
    let mut front_sticky = Vec::new();
    let mut rear_nonsticky = Vec::new();
    let mut seen = HashSet::new();

    for (name, right_value) in &right_props {
        if eq_value_swp(
            name,
            &StickinessProperty::FrontSticky.value(),
            matches!(mode, SymbolMode::Positioned),
        ) || eq_value_swp(
            name,
            &StickinessProperty::RearNonsticky.value(),
            matches!(mode, SymbolMode::Positioned),
        ) {
            continue;
        }
        seen.insert(key_identity(*name));

        let left_present = left_map.contains_key(&key_identity(*name));
        let left_value = left_map
            .get(&key_identity(*name))
            .copied()
            .unwrap_or(Value::NIL);
        let default_entry = default_nonsticky
            .as_ref()
            .and_then(|value| assq_cdr(value, *name, mode));
        let default_rear_nonsticky = default_entry.as_ref().is_some_and(|v| v.is_truthy());
        let default_front_sticky = default_entry.is_some_and(|v| v.is_nil());

        let mut use_left = left_present
            && !(matches_rear_nonsticky(left_rear, *name, mode) || default_rear_nonsticky);
        let mut use_right = matches_front_sticky(right_front, *name, mode) || default_front_sticky;
        if use_left && use_right {
            if left_value.is_nil() {
                use_left = false;
            } else if right_value.is_nil() {
                use_right = false;
            }
        }

        if use_left {
            merged_props.push((*name, left_value));
            if matches_front_sticky(left_front, *name, mode) {
                front_sticky.push(*name);
            }
            if matches_rear_nonsticky(left_rear, *name, mode) {
                rear_nonsticky.push(*name);
            }
        } else if use_right {
            merged_props.push((*name, *right_value));
            if matches_front_sticky(right_front, *name, mode) {
                front_sticky.push(*name);
            }
            if matches_rear_nonsticky(right_rear, *name, mode) {
                rear_nonsticky.push(*name);
            }
        }
    }

    for (name, left_value) in &left_props {
        if eq_value_swp(
            name,
            &StickinessProperty::FrontSticky.value(),
            matches!(mode, SymbolMode::Positioned),
        ) || eq_value_swp(
            name,
            &StickinessProperty::RearNonsticky.value(),
            matches!(mode, SymbolMode::Positioned),
        ) || seen.contains(&key_identity(*name))
        {
            continue;
        }

        let default_entry = default_nonsticky
            .as_ref()
            .and_then(|value| assq_cdr(value, *name, mode));
        let default_rear_nonsticky = default_entry.as_ref().is_some_and(|v| v.is_truthy());
        let default_front_sticky = default_entry.is_some_and(|v| v.is_nil());
        let left_nonsticky = matches_rear_nonsticky(left_rear, *name, mode);
        let right_sticky = matches_front_sticky(right_front, *name, mode) || default_front_sticky;

        if !(left_nonsticky || default_rear_nonsticky) {
            merged_props.push((*name, *left_value));
            if matches_front_sticky(left_front, *name, mode) {
                front_sticky.push(*name);
            }
        } else if right_sticky {
            front_sticky.push(*name);
            if matches_rear_nonsticky(right_rear, *name, mode) {
                rear_nonsticky.push(*name);
            }
        }
    }

    if !rear_nonsticky.is_empty() {
        merged_props.insert(
            0,
            (
                StickinessProperty::RearNonsticky.value(),
                Value::list(rear_nonsticky),
            ),
        );
    }

    let category_front_sticky_t = merged_props
        .iter()
        .find_map(|(name, value)| {
            (eq_value_swp(
                name,
                &Value::symbol("category"),
                matches!(mode, SymbolMode::Positioned),
            ))
            .then(|| value.as_symbol_id(mode))
            .flatten()
        })
        .and_then(|category| {
            obarray.get_property_id(category, StickinessProperty::FrontSticky.symbol_id())
        })
        .is_some_and(|value| {
            eq_value_swp(&value, &Value::T, matches!(mode, SymbolMode::Positioned))
        });

    if !front_sticky.is_empty() && !category_front_sticky_t {
        merged_props.insert(
            0,
            (
                StickinessProperty::FrontSticky.value(),
                Value::list(front_sticky),
            ),
        );
    }

    merged_props
}

fn matches_front_sticky(value: Value, prop: Value, mode: SymbolMode) -> bool {
    eq_value_swp(&value, &Value::T, matches!(mode, SymbolMode::Positioned))
        || value_list_contains(&value, prop, mode)
}

fn matches_rear_nonsticky(value: Value, prop: Value, mode: SymbolMode) -> bool {
    if value.is_nil() {
        return false;
    }
    if value.is_cons() {
        return value_list_contains(&value, prop, mode);
    }
    true
}

fn assq_cdr(list: &Value, prop: Value, mode: SymbolMode) -> Option<Value> {
    // GNU `assq`: EQ on the keys. `Value ==` is DEEP equal (the documented
    // footgun) — besides the per-element cost, it would MATCH an `equal`
    // (non-eq) string/float key GNU's assq skips.
    let mut cursor = *list;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        if entry.is_cons()
            && eq_value_swp(
                &entry.cons_car(),
                &prop,
                matches!(mode, SymbolMode::Positioned),
            )
        {
            return Some(entry.cons_cdr());
        }
        cursor = cursor.cons_cdr();
    }
    None
}

fn value_list_contains(list: &Value, prop: Value, mode: SymbolMode) -> bool {
    // GNU `memq`: EQ on the members (see `assq_cdr` on the `==` footgun).
    let mut cursor = *list;
    while cursor.is_cons() {
        let item = cursor.cons_car();
        if eq_value_swp(&item, &prop, matches!(mode, SymbolMode::Positioned)) {
            return true;
        }
        cursor = cursor.cons_cdr();
    }
    false
}

/// GNU `CHECK_FIXNUM`: strict integer check signaling `integerp`, used by the
/// string-object LIMIT arms of the single-char-property scans below (GNU
/// textprop.c takes LIMIT with CHECK_FIXNUM on the string path but
/// CHECK_FIXNUM_COERCE_MARKER on the buffer path). Distinct from the
/// marker-coercing `expect_integer_or_marker_in_buffers` used on buffer paths.
fn expect_int_strict(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integerp"), *value],
        )),
    }
}

/// Resolve the non-string OBJECT argument of
/// `next-single-char-property-change` and
/// `previous-single-char-property-change`, matching GNU `src/textprop.c:809-810`
/// and `896-897`: `if (! NILP (object)) CHECK_BUFFER (object);`.
fn single_char_property_change_buffer_id(
    buffers: &crate::buffer::BufferManager,
    object: Option<&Value>,
) -> Result<crate::buffer::BufferId, Flow> {
    match object {
        None => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_nil() => buffers
            .current_buffer()
            .map(|b| b.id)
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")])),
        Some(v) if v.is_buffer() => v
            .as_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("Invalid buffer")])),
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("bufferp"), *other],
        )),
    }
}

/// Which buffer storage layers may carry any watched property key for a
/// single-char-property-change scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WatchedPropertyCarriers {
    overlays: OverlayPropertyPresence,
    text_props: bool,
}

impl WatchedPropertyCarriers {
    fn detect(
        buf: &crate::buffer::buffer::Buffer,
        resolver: &CharPropertyResolver<'_>,
        watch_keys: &CharPropertyWatchKeys,
    ) -> Self {
        Self {
            overlays: resolver.overlay_presence(&buf.overlays),
            text_props: !buf.text_props_property_names_are_absent(watch_keys.as_slice()),
        }
    }

    #[inline]
    fn includes_overlays(self) -> bool {
        self.overlays != OverlayPropertyPresence::Absent
    }

    #[inline]
    fn includes_text_props(self) -> bool {
        self.text_props
    }

    #[inline]
    fn is_empty(self) -> bool {
        !self.includes_overlays() && !self.text_props
    }
}

pub(crate) fn builtin_next_single_char_property_change_in_buffers<
    'a,
    Vars: EditVariableRead<'a>,
    F: Fn(WindowId) -> WindowBufferLookup,
>(
    vars: Vars,
    window_lookup: F,
    buffers: &crate::buffer::BufferManager,
    args: &[Value],
) -> EvalResult {
    builtin_next_single_char_property_change_in_buffers_with_symbols(
        vars,
        window_lookup,
        buffers,
        args,
        SymbolMode::Bare,
    )
}

#[doc(hidden)]
pub fn builtin_next_single_char_property_change_in_buffers_with_symbols<
    'a,
    Vars: EditVariableRead<'a>,
    F: Fn(WindowId) -> WindowBufferLookup,
>(
    vars: Vars,
    _window_lookup: F,
    buffers: &crate::buffer::BufferManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_min_args("next-single-char-property-change", args, 2)?;
    expect_max_args("next-single-char-property-change", args, 4)?;

    if let Some(str_val) = args.get(2).filter(|v| v.is_string()) {
        let result = builtin_next_single_property_change_in_state(vars, buffers, args)?;
        if !result.is_nil() {
            return Ok(result);
        }
        let s = str_val
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        if let Some(limit) = args.get(3)
            && !limit.is_nil()
        {
            return Ok(Value::fixnum(expect_int_strict(limit)?));
        }
        return Ok(Value::fixnum(s.schars() as i64));
    }

    let object = args.get(2);
    // GNU textprop.c:809-818 / 896-905 check `CHECK_BUFFER (object)` before
    // `CHECK_FIXNUM_COERCE_MARKER (position)`.
    let buf_id = single_char_property_change_buffer_id(buffers, object)?;
    let position = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let prop = expect_property_key(&args[1])?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
    let accessible = buf.accessible_emacs_byte_region();
    let point_max = byte_to_elisp_pos(buf, accessible.end());

    // Validate `position` identically to GNU `Fget_char_property(position, prop, object)`.
    let start_byte =
        validate_buffer_point_emacs_byte_pos_raw(buf, position, Value::fixnum(position))?;
    let resolver = CharPropertyResolver::snapshot_for_buffer(vars, buf, prop);
    let watch_keys = resolver.watch_keys();
    let carriers = WatchedPropertyCarriers::detect(buf, &resolver, &watch_keys);
    let priority_policy = if carriers.includes_overlays() {
        OverlayPriorityPolicy::snapshot_for_buffer(vars, buf)
    } else {
        OverlayPriorityPolicy::UniformZero
    };

    let initial_value = if carriers.includes_overlays() {
        if let Some((value, _overlay)) = buffer_overlay_property_at_byte_pos_with_policy(
            vars,
            buffers,
            buf,
            start_byte,
            &resolver,
            &priority_policy,
            None,
        ) {
            value
        } else {
            resolver.resolve_buffer_text_at_char_pos(
                buf,
                validated_lisp_char_pos(position).to_char_pos(),
                BufferPropertyLookupDomain::Accessible,
            )
        }
    } else {
        resolver.resolve_buffer_text_at_char_pos(
            buf,
            validated_lisp_char_pos(position).to_char_pos(),
            BufferPropertyLookupDomain::Accessible,
        )
    };
    let limit = match args.get(3) {
        Some(v) if !v.is_nil() => expect_integer_or_marker_in_buffers(buffers, v)?,
        _ => point_max,
    };

    if position >= limit {
        return Ok(Value::fixnum(limit.min(point_max)));
    }
    let clamped_limit = limit.min(point_max);
    if position >= clamped_limit {
        return Ok(Value::fixnum(clamped_limit));
    }
    if carriers.is_empty() {
        return Ok(Value::fixnum(clamped_limit));
    }

    let limit_byte = elisp_pos_to_byte(buf, validated_lisp_char_pos(clamped_limit));
    let is_positioned = matches!(mode, SymbolMode::Positioned);
    if carriers.includes_overlays() {
        let prop_of = |overlay: Value| {
            let plist = overlay.as_overlay_data().map_or(Value::NIL, |d| d.plist);
            Some(resolver.resolve_overlay_plist(plist))
        };
        let priority_resolution = match &priority_policy {
            OverlayPriorityPolicy::UniformZero => {
                crate::buffer::overlay::OverlayPriorityResolution::UniformZero
            }
            OverlayPriorityPolicy::Resolved(priority_resolver) => {
                crate::buffer::overlay::OverlayPriorityResolution::Lookup(move |overlay: Value| {
                    let plist = overlay.as_overlay_data().map_or(Value::NIL, |d| d.plist);
                    Some(priority_resolver.resolve_overlay_plist(plist))
                })
            }
        };
        let overlay_watch_keys = resolver.overlay_watch_keys(carriers.overlays);
        let found = buf.overlays.find_single_property_change_emacs_byte_pos(
            crate::buffer::overlay::OverlaySweepDirection::Forward,
            EmacsByteRange::new(start_byte, limit_byte),
            start_byte,
            overlay_watch_keys.as_slice(),
            initial_value,
            resolver.default.unwrap_or(Value::NIL),
            is_positioned,
            prop_of,
            priority_resolution,
            carriers.includes_text_props(),
            |cursor_byte, cap_byte| {
                buf.next_watched_property_state_change_after_emacs_byte_pos_bounded(
                    cursor_byte,
                    cap_byte,
                    watch_keys.as_slice(),
                )
                .filter(|&pos| pos < cap_byte)
            },
            |boundary_byte| {
                let char_pos = buf
                    .emacs_byte_pos_to_lisp_char_pos(boundary_byte)
                    .to_char_pos();
                resolver.resolve_buffer_text_at_char_pos(
                    buf,
                    char_pos,
                    BufferPropertyLookupDomain::Accessible,
                )
            },
        );
        return Ok(Value::fixnum(match found {
            Some(found_byte) => byte_to_elisp_pos(buf, found_byte).min(clamped_limit),
            None => clamped_limit,
        }));
    }

    let mut cursor_byte = start_byte;
    loop {
        let Some(next_byte) = buf.next_watched_property_state_change_after_emacs_byte_pos_bounded(
            cursor_byte,
            limit_byte,
            watch_keys.as_slice(),
        ) else {
            return Ok(Value::fixnum(clamped_limit));
        };
        if next_byte >= limit_byte {
            return Ok(Value::fixnum(clamped_limit));
        }
        let cursor = byte_to_elisp_pos(buf, next_byte);
        let value = resolver.resolve_buffer_text_at_char_pos(
            buf,
            validated_lisp_char_pos(cursor).to_char_pos(),
            BufferPropertyLookupDomain::Accessible,
        );
        if !eq_value_swp(&value, &initial_value, is_positioned) || cursor >= point_max {
            return Ok(Value::fixnum(cursor));
        }
        cursor_byte = next_byte;
    }
}

pub(crate) fn builtin_previous_single_char_property_change_in_buffers<
    'a,
    Vars: EditVariableRead<'a>,
    F: Fn(WindowId) -> WindowBufferLookup,
>(
    vars: Vars,
    window_lookup: F,
    buffers: &crate::buffer::BufferManager,
    args: &[Value],
) -> EvalResult {
    builtin_previous_single_char_property_change_in_buffers_with_symbols(
        vars,
        window_lookup,
        buffers,
        args,
        SymbolMode::Bare,
    )
}

#[doc(hidden)]
pub fn builtin_previous_single_char_property_change_in_buffers_with_symbols<
    'a,
    Vars: EditVariableRead<'a>,
    F: Fn(WindowId) -> WindowBufferLookup,
>(
    vars: Vars,
    _window_lookup: F,
    buffers: &crate::buffer::BufferManager,
    args: &[Value],
    mode: SymbolMode,
) -> EvalResult {
    expect_min_args("previous-single-char-property-change", &args, 2)?;
    expect_max_args("previous-single-char-property-change", &args, 4)?;

    if args.get(2).is_some_and(|v| v.is_string()) {
        let result = builtin_previous_single_property_change_in_state(vars, buffers, args)?;
        if !result.is_nil() {
            return Ok(result);
        }
        if let Some(limit) = args.get(3)
            && !limit.is_nil()
        {
            return Ok(Value::fixnum(expect_int_strict(limit)?));
        }
        return Ok(Value::fixnum(0));
    }

    let object = args.get(2);
    // GNU textprop.c:809-818 / 896-905 check `CHECK_BUFFER (object)` before
    // `CHECK_FIXNUM_COERCE_MARKER (position)`.
    let buf_id = single_char_property_change_buffer_id(buffers, object)?;
    let position = expect_integer_or_marker_in_buffers(buffers, &args[0])?;
    let prop = expect_property_key(&args[1])?;
    let buf = buffers
        .get(buf_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;
    let accessible = buf.accessible_emacs_byte_region();
    let point_min = byte_to_elisp_pos(buf, accessible.start());
    let limit = match args.get(3) {
        Some(v) if !v.is_nil() => expect_integer_or_marker_in_buffers(buffers, v)?,
        _ => point_min,
    };

    if position <= limit {
        return Ok(Value::fixnum(limit.max(point_min)));
    }

    let initial_position = position - i64::from(position >= 0);
    // Validate `initial_position` identically to GNU `Fget_char_property` and
    // `position` identically to `Fprevious_char_property_change`.
    let _ = validate_buffer_point_emacs_byte_pos_raw(
        buf,
        initial_position,
        Value::fixnum(initial_position),
    )?;
    let start_byte = EmacsBytePos::new(validate_buffer_point(buf, position)?);

    let resolver = CharPropertyResolver::snapshot_for_buffer(vars, buf, prop);
    let watch_keys = resolver.watch_keys();
    let carriers = WatchedPropertyCarriers::detect(buf, &resolver, &watch_keys);
    let priority_policy = if carriers.includes_overlays() {
        OverlayPriorityPolicy::snapshot_for_buffer(vars, buf)
    } else {
        OverlayPriorityPolicy::UniformZero
    };

    let initial_char_pos = validated_lisp_char_pos(initial_position).to_char_pos();
    let initial_sample_byte = buffer_char_to_emacs_byte_pos(buf, initial_char_pos);
    let initial_value = if carriers.includes_overlays() {
        if let Some((value, _overlay)) = buffer_overlay_property_at_byte_pos_with_policy(
            vars,
            buffers,
            buf,
            initial_sample_byte,
            &resolver,
            &priority_policy,
            None,
        ) {
            value
        } else {
            resolver.resolve_buffer_text_at_char_pos(
                buf,
                initial_char_pos,
                BufferPropertyLookupDomain::Accessible,
            )
        }
    } else {
        resolver.resolve_buffer_text_at_char_pos(
            buf,
            initial_char_pos,
            BufferPropertyLookupDomain::Accessible,
        )
    };
    let clamped_limit = limit.max(point_min);
    if position <= clamped_limit {
        return Ok(Value::fixnum(clamped_limit));
    }
    if carriers.is_empty() {
        return Ok(Value::fixnum(clamped_limit));
    }

    let limit_byte = elisp_pos_to_byte(buf, validated_lisp_char_pos(clamped_limit));
    let is_positioned = matches!(mode, SymbolMode::Positioned);
    if carriers.includes_overlays() {
        let prop_of = |overlay: Value| {
            let plist = overlay.as_overlay_data().map_or(Value::NIL, |d| d.plist);
            Some(resolver.resolve_overlay_plist(plist))
        };
        let priority_resolution = match &priority_policy {
            OverlayPriorityPolicy::UniformZero => {
                crate::buffer::overlay::OverlayPriorityResolution::UniformZero
            }
            OverlayPriorityPolicy::Resolved(priority_resolver) => {
                crate::buffer::overlay::OverlayPriorityResolution::Lookup(move |overlay: Value| {
                    let plist = overlay.as_overlay_data().map_or(Value::NIL, |d| d.plist);
                    Some(priority_resolver.resolve_overlay_plist(plist))
                })
            }
        };
        let overlay_watch_keys = resolver.overlay_watch_keys(carriers.overlays);
        let found = buf.overlays.find_single_property_change_emacs_byte_pos(
            crate::buffer::overlay::OverlaySweepDirection::Reverse,
            EmacsByteRange::new(limit_byte, start_byte),
            initial_sample_byte,
            overlay_watch_keys.as_slice(),
            initial_value,
            resolver.default.unwrap_or(Value::NIL),
            is_positioned,
            prop_of,
            priority_resolution,
            carriers.includes_text_props(),
            |cursor_byte, floor_byte| {
                let cursor_char = buf
                    .emacs_byte_pos_to_lisp_char_pos(cursor_byte)
                    .to_char_pos();
                let prev_char = cursor_char.get().checked_sub(1)?;
                let prev_char_byte = buffer_char_to_emacs_byte_pos(buf, CharPos0::new(prev_char));
                buf.previous_watched_property_state_change_before_emacs_byte_pos_bounded(
                    prev_char_byte,
                    floor_byte,
                    watch_keys.as_slice(),
                )
                .filter(|&pos| pos > floor_byte)
            },
            |boundary_byte| {
                let boundary_char = buf
                    .emacs_byte_pos_to_lisp_char_pos(boundary_byte)
                    .to_char_pos();
                resolver.resolve_buffer_text_at_char_pos(
                    buf,
                    CharPos0::new(boundary_char.get().saturating_sub(1)),
                    BufferPropertyLookupDomain::Accessible,
                )
            },
        );
        return Ok(Value::fixnum(match found {
            Some(found_byte) => byte_to_elisp_pos(buf, found_byte).max(clamped_limit),
            None => clamped_limit,
        }));
    }

    let mut cursor = position;
    loop {
        let prev_char_byte = elisp_pos_to_byte(buf, validated_lisp_char_pos(cursor - 1));
        let Some(prev_byte) = buf
            .previous_watched_property_state_change_before_emacs_byte_pos_bounded(
                prev_char_byte,
                limit_byte,
                watch_keys.as_slice(),
            )
            .filter(|&pos| pos > limit_byte)
        else {
            return Ok(Value::fixnum(clamped_limit));
        };
        let next_cursor = byte_to_elisp_pos(buf, prev_byte);
        if next_cursor <= clamped_limit {
            return Ok(Value::fixnum(clamped_limit));
        }
        let value = resolver.resolve_buffer_text_at_char_pos(
            buf,
            validated_lisp_char_pos(next_cursor - 1).to_char_pos(),
            BufferPropertyLookupDomain::Accessible,
        );
        if !eq_value_swp(&value, &initial_value, is_positioned) {
            return Ok(Value::fixnum(next_cursor));
        }
        cursor = next_cursor;
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod cycle_guard_tests {
    use super::*;

    #[test]
    fn cycle_safe_alias_iter_and_assq_rest_terminate_on_circular_lists() {
        crate::test_utils::init_test_tracing();
        let a = Value::symbol("alias-a");
        let b = Value::symbol("alias-b");
        let other = Value::symbol("other-prop");
        let target = Value::symbol("cursor-sensor-functions");

        // Self-looping 1-element alias tail: `(alias-a . #0)`.
        let ring1 = Value::cons(a, Value::NIL);
        ring1.set_cdr(ring1);
        let collected1: Vec<Value> = cycle_safe_alias_iter(ring1).collect();
        assert!(!collected1.is_empty());
        assert!(collected1.iter().all(|v| eq_value(v, &a)));

        // Prefix into a 2-element cycle: `(alias-a alias-b . #1)`.
        let tail = Value::cons(b, Value::NIL);
        tail.set_cdr(tail);
        let ring2 = Value::cons(a, tail);
        let collected2: Vec<Value> = cycle_safe_alias_iter(ring2).collect();
        assert!(collected2.iter().any(|v| eq_value(v, &a)));
        assert!(collected2.iter().any(|v| eq_value(v, &b)));

        // Circular outer alist missing `target` terminates and returns None.
        let outer = Value::cons(Value::cons(other, Value::cons(a, Value::NIL)), Value::NIL);
        outer.set_cdr(outer);
        assert!(assq_rest(outer, target).is_none());
    }
}
