//! GNU Emacs `merge_face_ref` / `merge_named_face` / `merge_face_vectors`
//! (`src/xfaces.c:2059-3026`).
//!
//! Single canonical Lisp-level face-reference merger shared by:
//! - `face-attributes-as-vector` (`src/xfaces.c:5363-5373`)
//! - `display-supports-face-attributes-p` (`src/xfaces.c:5710-5789`)
//! - `FrameFaceView` (`xfaces/mod.rs`), which shares `MAX_FACE_REF_DEPTH`,
//!   `MergePointGuard`, `FaceRefKind` / `classify_face_ref`,
//!   `inspect_filtered_wrapper`, and `collect_face_ref_list`.
//!
//! A face reference (`face_ref`) may be any of the five GNU shapes:
//! 1. `nil` (empty — merges nothing),
//! 2. a named face symbol or string (with `face-alias`, `face-remapping-alist`,
//!    `:inherit`, and `'reset` -> `default` expansion),
//! 3. a property list `(:attr val ...)`,
//! 4. a legacy `(foreground-color . "...")` / `(background-color . "...")` cons,
//! 5. a list of face references (merged tail-first so earlier entries win),
//! optionally wrapped in `(:filtered FILTER SPEC)`.

use std::ops::{Deref, DerefMut};
use std::sync::OnceLock;

use neovm_eval::emacs_core::eval::{Context, SpecpdlRootScopeState};
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::intern::{SymId, WellKnown, intern};
use neovm_value::tagged::SymbolMode;
use neovm_value::value::{Value, ValueKind};
use smallvec::SmallVec;
use strum::{EnumString, IntoStaticStr};

use crate::emacs_core::font::{
    FONT_SPEC_TAG, font_value_fields, font_value_text, font_vector_get_flexible, is_font,
    is_font_spec,
};
use crate::face::{
    Face as RuntimeFace, FontSlant, FontWeight, FontWidth, LFACE_ATTRS, LFACE_VECTOR_SIZE,
    LFaceAttr,
};
use crate::window::FrameId;

use super::height::gnu_height_merge_fixnum;
use super::{
    FaceAliasCyclePolicy, FaceColorResolver, FaceSentinel, MergePointKind, MergeStack,
    clear_lisp_face_font_prop, face_hash_entry_lisp_vector, face_id_eq, face_value_is_sentinel,
    lface_attr_eq, lookup_frame_face_hash_entry, lookup_frame_lisp_face_vector_by_symbol,
    resolve_face_designator, runtime_face_from_lisp_face_vector_resolved, same_object,
    unspecified_face_symbol,
};

/// Upper bound on recursive nesting depth (protects against pathological
/// nested list / `:filtered` cycles; flat lists are walked iteratively).
pub(super) const MAX_FACE_REF_DEPTH: usize = 128;

fn filtered_kw_id() -> SymId {
    static ID: OnceLock<SymId> = OnceLock::new();
    *ID.get_or_init(|| intern(":filtered"))
}

fn window_kw_id() -> SymId {
    static ID: OnceLock<SymId> = OnceLock::new();
    *ID.get_or_init(|| intern(":window"))
}

/// Strongly-typed handle to an `LFACE_VECTOR_SIZE`-element Lisp face attribute
/// vector (`[header, :family, :foundry, ..., :extend]`).
///
/// The backing `Value` is a live Lisp vector so rooting it on `specpdl_roots`
/// automatically keeps every merged attribute (strings, copied `font-spec`s,
/// computed heights) alive across Lisp height-function callbacks.
#[derive(Clone, Copy)]
pub(crate) struct LispFaceAttrVector(Value);

impl LispFaceAttrVector {
    /// Allocate a fresh vector filled with `unspecified` (including slot 0,
    /// matching GNU `Fface_attributes_as_vector` and
    /// `Fdisplay_supports_face_attributes_p`).
    pub(crate) fn unspecified() -> Self {
        Self(Value::vector(vec![
            unspecified_face_symbol();
            LFACE_VECTOR_SIZE
        ]))
    }

    /// Wrap an existing Lisp vector if it has `LFACE_VECTOR_SIZE` slots.
    fn from_lisp_vector(vector: Value) -> Option<Self> {
        let slots = vector.as_vector_data()?;
        (slots.len() == LFACE_VECTOR_SIZE).then_some(Self(vector))
    }

    /// Copy all slots into a fresh vector so mutating `reset` slots never
    /// modifies a frame's live `face_hash_table` vector in place.
    fn cloned(self) -> Self {
        let slots = self
            .0
            .as_vector_data()
            .map(|data| data.to_vec())
            .unwrap_or_else(|| vec![unspecified_face_symbol(); LFACE_VECTOR_SIZE]);
        Self(Value::vector(slots))
    }

    pub(crate) fn value(self) -> Value {
        self.0
    }

    pub(crate) fn get(self, attr: LFaceAttr) -> Value {
        super::lisp_face_vector_attr(self.0, attr).unwrap_or_else(unspecified_face_symbol)
    }

    pub(crate) fn set(self, attr: LFaceAttr, value: Value) {
        super::set_lisp_face_vector_attr(self.0, attr, value);
    }

    fn clear_font_prop(self, attr: LFaceAttr) {
        let _ = clear_lisp_face_font_prop(self.0, attr);
    }

    /// Realize this Lisp attribute vector into a runtime [`RuntimeFace`] using
    /// the same single canonical conversion as frame face realization.
    pub(crate) fn to_runtime_face(
        self,
        face_name: &str,
        resolver: FaceColorResolver<'_>,
    ) -> RuntimeFace {
        runtime_face_from_lisp_face_vector_resolved(face_name, self.0, resolver)
    }
}

/// The two legacy `(ATTR . COLOR)` face-ref attributes (`foreground-color` and
/// `background-color`, `src/xfaces.c:2727-2745`). Using a two-variant enum
/// makes all other `LFaceAttr` variants unrepresentable in `FaceRefKind::LegacyColor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LegacyColorAttr {
    Foreground,
    Background,
}

impl LegacyColorAttr {
    pub(super) const fn lface_attr(self) -> LFaceAttr {
        match self {
            Self::Foreground => LFaceAttr::Foreground,
            Self::Background => LFaceAttr::Background,
        }
    }

    pub(super) fn plist_keyword(self) -> Value {
        match self {
            Self::Foreground => Value::keyword("foreground-color"),
            Self::Background => Value::keyword("background-color"),
        }
    }
}

/// Exhaustive syntactic classification of a filtered GNU face reference
/// (`src/xfaces.c:2720-3023`).
pub(super) enum FaceRefKind {
    Empty,
    LegacyColor { attr: LegacyColorAttr, color: Value },
    Plist(Value),
    List(Value),
    Named(Value),
}

/// Result of unwrapping `(:filtered FILTER SPEC)` wrappers
/// (`src/xfaces.c:2621-2659`).
pub(super) enum FilterResult {
    Spec(Value),
    Invalid,
}

/// RAII guard that pushes `roots` onto `eval`'s specpdl root stack and
/// unconditionally restores the saved mark on drop (normal return, `?`
/// propagation, or panic unwind), while forwarding `&mut Context` via
/// `DerefMut`.
struct RootedContext<'a> {
    eval: &'a mut Context,
    mark: SpecpdlRootScopeState,
}

impl<'a> RootedContext<'a> {
    fn enter(eval: &'a mut Context, roots: &[Value]) -> Self {
        let mark = eval.save_specpdl_roots();
        for &root in roots {
            eval.push_specpdl_root(root);
        }
        Self { eval, mark }
    }
}

impl Deref for RootedContext<'_> {
    type Target = Context;

    fn deref(&self) -> &Self::Target {
        self.eval
    }
}

impl DerefMut for RootedContext<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.eval
    }
}

impl Drop for RootedContext<'_> {
    fn drop(&mut self) {
        self.eval.restore_specpdl_roots(self.mark);
    }
}

/// RAII guard for a pushed [`MergeStack`] entry that unconditionally pops on
/// drop while forwarding `&mut MergeStack` via `DerefMut`.
pub(super) struct MergePointGuard<'a> {
    stack: &'a mut MergeStack,
}

impl<'a> MergePointGuard<'a> {
    pub(super) fn enter(
        stack: &'a mut MergeStack,
        key: Value,
        kind: MergePointKind,
        symbol_mode: SymbolMode,
    ) -> Option<Self> {
        stack.push(key, kind, symbol_mode).then_some(Self { stack })
    }
}

impl Deref for MergePointGuard<'_> {
    type Target = MergeStack;

    fn deref(&self) -> &Self::Target {
        self.stack
    }
}

impl DerefMut for MergePointGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.stack
    }
}

impl Drop for MergePointGuard<'_> {
    fn drop(&mut self) {
        self.stack.pop();
    }
}

/// Merge `face_ref` on `frame_id` into a fresh `LispFaceAttrVector` initialized
/// to `unspecified`, matching GNU `merge_face_ref (NULL, f, face_ref, attrs,
/// true, NULL, 0)` (`src/xfaces.c:5368-5371`, `:5768-5770`).
pub(crate) fn merge_face_ref_for_frame(
    eval: &mut Context,
    frame_id: Option<FrameId>,
    face_ref: Value,
) -> Result<LispFaceAttrVector, Flow> {
    let target = LispFaceAttrVector::unspecified();
    let mut eval = RootedContext::enter(eval, &[target.value(), face_ref]);
    let mut stack = MergeStack::new();
    let _ = merge_face_ref_inner(&mut eval, frame_id, face_ref, target, &mut stack, 0)?;
    Ok(target)
}

/// Structural step returned by inspecting one `(:filtered FILTER SPEC)` wrapper
/// without mutating `eval`.
enum FilteredWrapperStep {
    /// `face_ref` is not a `(:filtered ...)` cons.
    NotFiltered,
    /// `filter` matched (`nil` or `face-filters-always-match`); continue with inner spec.
    Unwrap(Value),
    /// Syntactically valid `(:window PARAM VALUE)` filter (does not match when `w == NULL`).
    WindowFilter { parameter: Value },
    /// Malformed `(:filtered ...)` wrapper or unrecognized filter form.
    Invalid,
}

fn inspect_filtered_wrapper(eval: &Context, face_ref: Value) -> FilteredWrapperStep {
    let filtered_id = filtered_kw_id();
    let window_id = window_kw_id();
    let symbol_mode = eval.symbol_mode();

    if !face_ref.is_cons() {
        return FilteredWrapperStep::NotFiltered;
    }
    let head = face_ref.cons_car();
    if !face_id_eq(head, filtered_id, symbol_mode) {
        return FilteredWrapperStep::NotFiltered;
    }
    let rest = face_ref.cons_cdr();
    if !rest.is_cons() {
        return FilteredWrapperStep::Invalid;
    }
    let filter = rest.cons_car();
    let rest = rest.cons_cdr();
    if !rest.is_cons() {
        return FilteredWrapperStep::Invalid;
    }
    let filtered_spec = rest.cons_car();
    if !rest.cons_cdr().is_nil() {
        return FilteredWrapperStep::Invalid;
    }

    // GNU `evaluate_face_filter` (`src/xfaces.c:2556-2606`) with `w == NULL`:
    // 1. `nil` always matches.
    // 2. `face-filters-always-match` non-nil always matches (before
    //    validating `filter`).
    // 3. `(:window PARAM VALUE)`: marks `(put PARAM :filtered t)` if absent
    //    (performed by `unwrap_filtered_face_ref`, signaling
    //    `wrong-type-argument symbolp` if `PARAM` is not a symbol), and never
    //    matches when `w == NULL`.
    // 4. Anything else is an invalid filter.
    let always_match = eval
        .builtin_var_value_by_name("face-filters-always-match")
        .is_some_and(|v| !v.is_nil());
    if filter.is_nil() || always_match {
        return FilteredWrapperStep::Unwrap(filtered_spec);
    }
    if !filter.is_cons() || !face_id_eq(filter.cons_car(), window_id, symbol_mode) {
        return FilteredWrapperStep::Invalid;
    }
    let filter_rest = filter.cons_cdr();
    if !filter_rest.is_cons() {
        return FilteredWrapperStep::Invalid;
    }
    let parameter = filter_rest.cons_car();
    let value_cons = filter_rest.cons_cdr();
    if !value_cons.is_cons() || !value_cons.cons_cdr().is_nil() {
        return FilteredWrapperStep::Invalid;
    }

    FilteredWrapperStep::WindowFilter { parameter }
}

fn unwrap_filtered_face_ref(eval: &mut Context, mut face_ref: Value) -> Result<FilterResult, Flow> {
    let filtered_id = filtered_kw_id();

    for _ in 0..MAX_FACE_REF_DEPTH {
        let symbol_mode = eval.symbol_mode();
        match inspect_filtered_wrapper(eval, face_ref) {
            FilteredWrapperStep::NotFiltered => return Ok(FilterResult::Spec(face_ref)),
            FilteredWrapperStep::Unwrap(filtered_spec) => {
                if filtered_spec == face_ref {
                    return Ok(FilterResult::Spec(filtered_spec));
                }
                face_ref = filtered_spec;
            }
            FilteredWrapperStep::WindowFilter { parameter } => {
                // GNU `xfaces.c:2587-2588`: `if (NILP (Fget (parameter, QCfiltered)))
                // Fput (parameter, QCfiltered, Qt);`.
                let Some(param_sym) = parameter.as_symbol_id(symbol_mode) else {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("symbolp"), parameter],
                    ));
                };
                if eval
                    .obarray()
                    .get_property_id(param_sym, filtered_id)
                    .is_none_or(|v| v.is_nil())
                {
                    eval.obarray_mut()
                        .put_property_id(param_sym, filtered_id, Value::T)?;
                }
                // Valid `:window` filter does not match when `w == NULL`.
                return Ok(FilterResult::Spec(Value::NIL));
            }
            FilteredWrapperStep::Invalid => return Ok(FilterResult::Invalid),
        }
    }

    Ok(FilterResult::Invalid)
}

/// Pure read-only variant of [`unwrap_filtered_face_ref`] for callers that only
/// borrow `&Context` (such as `FrameFaceView`). Unwraps matching `(:filtered nil
/// SPEC)` and `face-filters-always-match` wrappers, rejects malformed filters,
/// and evaluates `(:window ...)` as non-matching (`nil`) without mutating
/// `obarray` symbol properties.
pub(super) fn unwrap_filtered_face_ref_readonly(
    eval: &Context,
    mut face_ref: Value,
) -> FilterResult {
    for _ in 0..MAX_FACE_REF_DEPTH {
        match inspect_filtered_wrapper(eval, face_ref) {
            FilteredWrapperStep::NotFiltered => return FilterResult::Spec(face_ref),
            FilteredWrapperStep::Unwrap(filtered_spec) => {
                if filtered_spec == face_ref {
                    return FilterResult::Spec(filtered_spec);
                }
                face_ref = filtered_spec;
            }
            FilteredWrapperStep::WindowFilter { .. } => return FilterResult::Spec(Value::NIL),
            FilteredWrapperStep::Invalid => return FilterResult::Invalid,
        }
    }

    FilterResult::Invalid
}

pub(super) fn classify_face_ref(face_ref: Value, symbol_mode: SymbolMode) -> FaceRefKind {
    if face_ref.is_nil() {
        return FaceRefKind::Empty;
    }
    if !face_ref.is_cons() {
        return FaceRefKind::Named(face_ref);
    }

    let first = face_ref.cons_car();
    let tail = face_ref.cons_cdr();
    if face_id_eq(first, WellKnown::ForegroundColor.id(), symbol_mode) {
        return FaceRefKind::LegacyColor {
            attr: LegacyColorAttr::Foreground,
            color: tail,
        };
    }
    if face_id_eq(first, WellKnown::BackgroundColor.id(), symbol_mode) {
        return FaceRefKind::LegacyColor {
            attr: LegacyColorAttr::Background,
            color: tail,
        };
    }
    // GNU `xfaces.c:2749-2750`: `SYMBOLP (first) && *SDATA (SYMBOL_NAME (first)) == ':'`.
    if first
        .as_symbol_lisp_string(symbol_mode)
        .is_some_and(|name| name.as_bytes().first() == Some(&b':'))
    {
        return FaceRefKind::Plist(face_ref);
    }

    FaceRefKind::List(face_ref)
}

/// Elements collected iteratively from a face-reference list (`src/xfaces.c:3002-3014`)
/// with Floyd cycle detection and mixed-tail boundary preservation.
pub(super) struct CollectedFaceRefList {
    pub(super) elements: SmallVec<[Value; 8]>,
    pub(super) cyclic: bool,
}

/// Iteratively collect elements of a face-reference list, stopping on a cycle
/// or whenever a `cdr` begins a non-list face-ref cons (`(:attr ...)`,
/// `(foreground-color . ...)`, `(:filtered ...)`), and preserving any non-nil
/// tail intact so callers merge tail-first.
pub(super) fn collect_face_ref_list(list: Value, symbol_mode: SymbolMode) -> CollectedFaceRefList {
    let mut elements = SmallVec::new();
    let mut cur = list;
    let mut tortoise = list;
    let mut advance_tortoise = false;
    let mut cyclic = false;
    let filtered_id = filtered_kw_id();

    while cur.is_cons() {
        elements.push(cur.cons_car());
        cur = cur.cons_cdr();
        if advance_tortoise {
            if tortoise.is_cons() {
                tortoise = tortoise.cons_cdr();
            }
            if cur == tortoise {
                cyclic = true;
                break;
            }
        }
        advance_tortoise = !advance_tortoise;
        // GNU `merge_face_ref` (`src/xfaces.c:3005-3014`) recurses on every
        // `cdr` step, re-running `filter_face_ref` and re-classifying `next`.
        // Stop flattening whenever `cur` begins a non-list face-ref cons such
        // as `'(bold :foreground "blue")`, `'((:box t) foreground-color . "red")`,
        // or `'((:box t) :filtered nil (:foreground "red"))` so `cur` is merged
        // intact as the tail face-ref.
        if cur.is_cons()
            && (face_id_eq(cur.cons_car(), filtered_id, symbol_mode)
                || !matches!(classify_face_ref(cur, symbol_mode), FaceRefKind::List(_)))
        {
            break;
        }
    }
    // Push any remaining non-nil tail (a non-list face-ref cons or an improper
    // dotted tail `(a . b)`) intact so it is merged first.
    if !cyclic && !cur.is_nil() {
        elements.push(cur);
    }

    CollectedFaceRefList { elements, cyclic }
}

/// Collect key/value pairs from an inline face plist with Floyd cycle
/// detection, stopping cleanly at any odd/improper tail (`src/xfaces.c:2806`).
///
/// Read-only/non-callback counterpart to `merge_face_plist` (which streams
/// in-place so `:height` Lisp callbacks can observe cdr mutations mid-walk).
pub(super) fn collect_plist_pairs(plist: Value) -> SmallVec<[Value; 16]> {
    let mut items = SmallVec::new();
    let mut cur = plist;
    let mut tortoise = plist;
    let mut advance_tortoise = false;

    while cur.is_cons() && cur.cons_cdr().is_cons() {
        let next_cdr = cur.cons_cdr();
        items.push(cur.cons_car());
        items.push(next_cdr.cons_car());
        cur = next_cdr.cons_cdr();

        if advance_tortoise {
            if tortoise.is_cons() && tortoise.cons_cdr().is_cons() {
                tortoise = tortoise.cons_cdr().cons_cdr();
            }
            if cur == tortoise {
                break;
            }
        }
        advance_tortoise = !advance_tortoise;
    }

    items
}

fn merge_face_ref_inner(
    eval: &mut Context,
    frame_id: Option<FrameId>,
    face_ref: Value,
    to: LispFaceAttrVector,
    stack: &mut MergeStack,
    depth: usize,
) -> Result<bool, Flow> {
    if depth >= MAX_FACE_REF_DEPTH {
        return Ok(false);
    }

    let face_ref = match unwrap_filtered_face_ref(eval, face_ref)? {
        FilterResult::Spec(spec) => spec,
        FilterResult::Invalid => return Ok(false),
    };

    let symbol_mode = eval.symbol_mode();
    match classify_face_ref(face_ref, symbol_mode) {
        FaceRefKind::Empty => Ok(true),
        FaceRefKind::LegacyColor { attr, color } => {
            if color.is_string() {
                to.set(attr.lface_attr(), color);
                Ok(true)
            } else {
                Ok(false)
            }
        }
        FaceRefKind::Plist(plist) => merge_face_plist(eval, frame_id, plist, to, stack, depth),
        FaceRefKind::List(list) => merge_face_ref_list(eval, frame_id, list, to, stack, depth),
        FaceRefKind::Named(name) => merge_named_face(eval, frame_id, name, to, stack, depth),
    }
}

/// Iteratively walk a list of face references (including improper dotted tails
/// and arbitrarily long lists beyond `MAX_FACE_REF_DEPTH`), root every
/// element against Lisp `:height` callbacks, and merge tail-first so earlier
/// entries take precedence (`src/xfaces.c:3002-3014`).
fn merge_face_ref_list(
    eval: &mut Context,
    frame_id: Option<FrameId>,
    list: Value,
    to: LispFaceAttrVector,
    stack: &mut MergeStack,
    depth: usize,
) -> Result<bool, Flow> {
    let collected = collect_face_ref_list(list, eval.symbol_mode());
    let mut eval = RootedContext::enter(eval, &collected.elements);
    let mut ok = !collected.cyclic;
    for &elem in collected.elements.iter().rev() {
        if !merge_face_ref_inner(&mut eval, frame_id, elem, to, stack, depth + 1)? {
            ok = false;
        }
    }
    Ok(ok)
}

fn merge_face_plist(
    eval: &mut Context,
    frame_id: Option<FrameId>,
    plist: Value,
    to: LispFaceAttrVector,
    stack: &mut MergeStack,
    depth: usize,
) -> Result<bool, Flow> {
    let mut ok = true;
    let mut cur = plist;
    let mut tortoise = plist;
    let mut advance_tortoise = false;

    while cur.is_cons() && cur.cons_cdr().is_cons() {
        let keyword = cur.cons_car();
        let value = cur.cons_cdr().cons_car();

        let symbol_mode = eval.symbol_mode();
        if !face_value_is_sentinel(value, FaceSentinel::Unspecified, symbol_mode) {
            // GNU `merge_face_ref` (`src/xfaces.c:2813-2989`) matches attribute
            // keywords by `EQ` (`lface_attr_eq`), not by symbol name.
            let attr_ok = match lface_attr_eq(keyword, symbol_mode) {
                None => false,
                Some(attr) => {
                    let is_t = same_object(value, Value::T, symbol_mode);
                    match attr {
                        LFaceAttr::Family | LFaceAttr::Foundry => {
                            if value.is_string() {
                                to.set(attr, value);
                                to.clear_font_prop(attr);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Height => {
                            // Root `cur`, `tortoise`, and `value` across Lisp
                            // height callbacks in case the callback mutates
                            // `plist` and triggers GC.
                            let merged = {
                                let mut eval = RootedContext::enter(eval, &[cur, tortoise, value]);
                                merge_face_heights(
                                    &mut eval,
                                    value,
                                    to.get(LFaceAttr::Height),
                                    Value::NIL,
                                )?
                            };
                            if !merged.is_nil() {
                                to.set(LFaceAttr::Height, merged);
                                to.clear_font_prop(LFaceAttr::Height);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Weight => {
                            if value
                                .as_symbol_name(symbol_mode)
                                .and_then(FontWeight::from_symbol)
                                .is_some()
                            {
                                to.set(LFaceAttr::Weight, value);
                                to.clear_font_prop(LFaceAttr::Weight);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Slant => {
                            if value
                                .as_symbol_name(symbol_mode)
                                .and_then(FontSlant::from_symbol)
                                .is_some()
                            {
                                to.set(LFaceAttr::Slant, value);
                                to.clear_font_prop(LFaceAttr::Slant);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Width => {
                            if value
                                .as_symbol_name(symbol_mode)
                                .and_then(FontWidth::from_symbol)
                                .is_some()
                            {
                                to.set(LFaceAttr::Width, value);
                                to.clear_font_prop(LFaceAttr::Width);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Underline => {
                            if is_t || value.is_nil() || value.is_string() || value.is_cons() {
                                to.set(LFaceAttr::Underline, value);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Overline | LFaceAttr::StrikeThrough => {
                            if is_t || value.is_nil() || value.is_string() {
                                to.set(attr, value);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Box => {
                            let normalized = if is_t { Value::fixnum(1) } else { value };
                            if normalized.as_fixnum().is_some_and(|n| n != 0)
                                || normalized.is_string()
                                || normalized.is_cons()
                                || normalized.is_nil()
                            {
                                to.set(LFaceAttr::Box, normalized);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::InverseVideo | LFaceAttr::Extend => {
                            if is_t || value.is_nil() {
                                to.set(attr, value);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Foreground
                        | LFaceAttr::DistantForeground
                        | LFaceAttr::Background => {
                            if value.is_string() {
                                to.set(attr, value);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Stipple => {
                            if value.is_nil()
                                || neovm_eval::emacs_core::builtins::bitmap_spec_p(value)
                            {
                                to.set(LFaceAttr::Stipple, value);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Font => {
                            if is_font(&value) {
                                to.set(LFaceAttr::Font, value);
                                true
                            } else {
                                false
                            }
                        }
                        LFaceAttr::Inherit => {
                            let mut eval = RootedContext::enter(eval, &[cur, tortoise, value]);
                            merge_face_ref_inner(&mut eval, frame_id, value, to, stack, depth + 1)?
                        }
                        // GNU `merge_face_ref` (`src/xfaces.c:2988-2989`) does not accept
                        // `:fontset` in inline attribute plists.
                        LFaceAttr::Fontset => false,
                    }
                }
            };
            if !attr_ok {
                ok = false;
            }
        }

        // Advance AFTER the attribute body, matching GNU `xfaces.c:2997`, so
        // mutations to `cur`'s cdr inside a `:height` callback are observed.
        let next_cdr = cur.cons_cdr();
        cur = if next_cdr.is_cons() {
            next_cdr.cons_cdr()
        } else {
            Value::NIL
        };

        // Floyd tortoise-hare cycle detection on plist cons chain.
        if advance_tortoise {
            if tortoise.is_cons() && tortoise.cons_cdr().is_cons() {
                tortoise = tortoise.cons_cdr().cons_cdr();
            }
            if cur == tortoise {
                return Ok(false);
            }
        }
        advance_tortoise = !advance_tortoise;
    }

    Ok(ok)
}

fn merge_named_face(
    eval: &mut Context,
    frame_id: Option<FrameId>,
    face_name: Value,
    to: LispFaceAttrVector,
    stack: &mut MergeStack,
    depth: usize,
) -> Result<bool, Flow> {
    // GNU `merge_named_face` (`src/xfaces.c:2511-2517`): push `(face_name,
    // NORMAL)` BEFORE `get_lface_attributes` resolves `face-alias` and pushes
    // `(resolved, REMAP)`, so alias + remapping cycles break at the exact same
    // merge point as GNU. Root `face_name` while it resides in `stack` in case
    // it is a heap string unwrapped from a `(:filtered ...)` spec.
    let symbol_mode = eval.symbol_mode();
    let mut eval = RootedContext::enter(eval, &[face_name]);
    let Some(mut stack) =
        MergePointGuard::enter(stack, face_name, MergePointKind::Normal, symbol_mode)
    else {
        return Ok(false);
    };
    let Some((from, ok, resolved_key)) =
        get_lface_attributes(&mut eval, frame_id, face_name, &mut stack, depth + 1)?
    else {
        return Ok(false);
    };
    if !ok {
        return Ok(false);
    }

    // GNU `merge_named_face` (`src/xfaces.c:2518-2525`): expand `'reset`
    // slots to the frame's `default` face attributes before merging.
    let symbol_mode = eval.symbol_mode();
    let default_key = Value::symbol(&WellKnown::Default);
    let from_for_merge = if !same_object(resolved_key, default_key, symbol_mode)
        && has_reset_slot(from, symbol_mode)
        && let Some(default_vec) = lookup_lface_vector_no_remap(&eval, frame_id, default_key)
    {
        let expanded = from.cloned();
        for attr in LFACE_ATTRS {
            if face_value_is_sentinel(expanded.get(attr), FaceSentinel::Reset, symbol_mode) {
                expanded.set(attr, default_vec.get(attr));
            }
        }
        expanded
    } else {
        from
    };

    let mut eval = RootedContext::enter(&mut eval, &[from_for_merge.value()]);
    merge_face_vectors(
        &mut eval,
        frame_id,
        from_for_merge,
        to,
        &mut stack,
        depth + 1,
    )?;
    Ok(true)
}

fn has_reset_slot(vector: LispFaceAttrVector, symbol_mode: SymbolMode) -> bool {
    LFACE_ATTRS
        .iter()
        .any(|&attr| face_value_is_sentinel(vector.get(attr), FaceSentinel::Reset, symbol_mode))
}

fn get_lface_attributes(
    eval: &mut Context,
    frame_id: Option<FrameId>,
    face_name: Value,
    stack: &mut MergeStack,
    depth: usize,
) -> Result<Option<(LispFaceAttrVector, bool, Value)>, Flow> {
    let Ok(resolved) = resolve_face_designator(eval, face_name, FaceAliasCyclePolicy::UseDefault)
    else {
        return Ok(None);
    };
    let Some(resolved_name) = resolved.name() else {
        return Ok(None);
    };
    let resolved_key = resolved_name.symbol();

    // GNU `get_lface_attributes` (`src/xfaces.c:2139-2160`): consult
    // `face-remapping-alist` only when resolving against a frame.
    let symbol_mode = eval.symbol_mode();
    if frame_id.is_some()
        && let Some(remap_spec) = lookup_face_remapping(eval, resolved_key)
        && let Some(mut stack) =
            MergePointGuard::enter(stack, resolved_key, MergePointKind::Remap, symbol_mode)
    {
        let remapped = LispFaceAttrVector::unspecified();
        let mut eval = RootedContext::enter(eval, &[remapped.value(), remap_spec]);
        let ok = merge_face_ref_inner(
            &mut eval,
            frame_id,
            remap_spec,
            remapped,
            &mut stack,
            depth + 1,
        )?;
        return Ok(Some((remapped, ok, resolved_key)));
    }

    Ok(lookup_lface_vector_no_remap(eval, frame_id, resolved_key)
        .map(|vec| (vec, true, resolved_key)))
}

fn lookup_face_remapping(eval: &Context, face_key: Value) -> Option<Value> {
    let symbol_mode = eval.symbol_mode();
    let mut alist = eval.builtin_var_value_by_name("face-remapping-alist")?;
    let mut tortoise = alist;
    let mut advance_tortoise = false;
    while alist.is_cons() {
        let entry = alist.cons_car();
        if entry.is_cons() && same_object(entry.cons_car(), face_key, symbol_mode) {
            return Some(entry.cons_cdr());
        }
        alist = alist.cons_cdr();
        if advance_tortoise {
            if tortoise.is_cons() {
                tortoise = tortoise.cons_cdr();
            }
            if alist == tortoise {
                return None;
            }
        }
        advance_tortoise = !advance_tortoise;
    }
    None
}

fn lookup_lface_vector_no_remap(
    eval: &Context,
    frame_id: Option<FrameId>,
    face_key: Value,
) -> Option<LispFaceAttrVector> {
    let entry = match frame_id {
        Some(fid) => lookup_frame_lisp_face_vector_by_symbol(eval, fid, face_key),
        None => eval
            .builtin_var_value_by_name("face--new-frame-defaults")
            .and_then(|table| lookup_frame_face_hash_entry(table, face_key)),
    }?;
    face_hash_entry_lisp_vector(entry).and_then(LispFaceAttrVector::from_lisp_vector)
}

/// Mirrors GNU `merge_face_vectors` (`src/xfaces.c:2298-2388`).
fn merge_face_vectors(
    eval: &mut Context,
    frame_id: Option<FrameId>,
    from: LispFaceAttrVector,
    to: LispFaceAttrVector,
    stack: &mut MergeStack,
    depth: usize,
) -> Result<(), Flow> {
    let symbol_mode = eval.symbol_mode();
    let inherit = from.get(LFaceAttr::Inherit);
    if !face_value_is_sentinel(inherit, FaceSentinel::Unspecified, symbol_mode) && !inherit.is_nil()
    {
        // Root `inherit` separately in case `from` is a live frame face vector
        // mutated by a Lisp `:height` callback inside `inherit`.
        let mut eval = RootedContext::enter(eval, &[inherit]);
        let _ = merge_face_ref_inner(&mut eval, frame_id, inherit, to, stack, depth + 1)?;
    }

    let from_font = from.get(LFaceAttr::Font);
    let merged_font = if is_font_spec(&from_font) {
        let to_font = to.get(LFaceAttr::Font);
        let font = if !face_value_is_sentinel(to_font, FaceSentinel::Unspecified, symbol_mode)
            && is_font(&to_font)
        {
            merge_font_spec_values(from_font, to_font)
        } else {
            copy_font_spec_value(from_font)
        };
        to.set(LFaceAttr::Font, font);
        Some(font)
    } else {
        None
    };

    // Root `merged_font` across the attribute loop: `clear_font_prop` on
    // `:family` / `:foundry` / `:width` replaces `to[Font]` before `:height`
    // callbacks run, which would otherwise leave `merged_font` unrooted.
    let font_root = merged_font.unwrap_or(Value::NIL);
    {
        let mut eval = RootedContext::enter(eval, &[font_root]);
        for attr in LFACE_ATTRS {
            let val = from.get(attr);
            let symbol_mode = eval.symbol_mode();
            if face_value_is_sentinel(val, FaceSentinel::Unspecified, symbol_mode) {
                continue;
            }
            if attr == LFaceAttr::Height && !val.is_fixnum() {
                let current = to.get(LFaceAttr::Height);
                let merged = merge_face_heights(&mut eval, val, current, current)?;
                to.set(LFaceAttr::Height, merged);
                to.clear_font_prop(LFaceAttr::Height);
            } else if attr != LFaceAttr::Font && !same_object(to.get(attr), val, symbol_mode) {
                to.set(attr, val);
                if matches!(
                    attr,
                    LFaceAttr::Family
                        | LFaceAttr::Foundry
                        | LFaceAttr::Width
                        | LFaceAttr::Height
                        | LFaceAttr::Weight
                        | LFaceAttr::Slant
                ) {
                    to.clear_font_prop(attr);
                }
            }
        }

        if let Some(font) = merged_font {
            apply_merged_font_spec_overrides(font, to, eval.symbol_mode());
        }
    }

    // GNU `merge_face_vectors` (`src/xfaces.c:2385-2387`): `to` is an absolute
    // attribute vector whose `:inherit` slot is normalized to `nil`.
    to.set(LFaceAttr::Inherit, Value::NIL);
    Ok(())
}

/// Mirrors GNU `merge_face_heights` (`src/xfaces.c:2253-2285`), using
/// `eval.safe_funcall` so `inhibit-redisplay` is bound to `t`, signals are
/// muted to `nil`, and `throw` still unwinds cleanly.
fn merge_face_heights(
    eval: &mut Context,
    from: Value,
    to: Value,
    invalid: Value,
) -> Result<Value, Flow> {
    match from.kind() {
        ValueKind::Fixnum(_) => Ok(from),
        ValueKind::Float => {
            let scale = from.xfloat();
            match to.kind() {
                ValueKind::Fixnum(base) => Ok(Value::fixnum(i64::from(gnu_height_merge_fixnum(
                    scale * base as f64,
                )))),
                ValueKind::Float => Ok(Value::make_float(scale * to.xfloat())),
                _ if face_value_is_sentinel(to, FaceSentinel::Unspecified, eval.symbol_mode()) => {
                    Ok(from)
                }
                _ => Ok(invalid),
            }
        }
        _ => {
            let is_fn = neovm_eval::emacs_core::builtins::builtin_functionp_1(eval, from)
                .is_ok_and(|val| !val.is_nil());
            if !is_fn {
                return Ok(invalid);
            }
            // GNU `safe_calln (from, to)` returns `nil` on muted error and
            // propagates `throw` (`Flow::Throw`).
            let result = eval.safe_funcall(from, &[to][..])?;
            if to.is_fixnum() && !result.is_fixnum() {
                Ok(invalid)
            } else {
                Ok(result)
            }
        }
    }
}

/// Typed vocabulary for GNU's fixed font-spec/font-object property keys
/// (`0..FONT_EXTRA_INDEX` plus object-only and `:font-entity` keys,
/// `src/font.c:4185-4208`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum FontSpecPropKey {
    Type,
    Foundry,
    Family,
    Adstyle,
    Registry,
    Weight,
    Slant,
    Width,
    Size,
    Dpi,
    Spacing,
    Avgwidth,
    Height,
    Name,
    FullName,
    File,
    FontEntity,
}

impl FontSpecPropKey {
    fn from_value(key: Value) -> Option<Self> {
        key.as_bare_symbol_name()?
            .trim_start_matches(':')
            .parse()
            .ok()
    }

    fn as_str(self) -> &'static str {
        self.into()
    }

    fn is_object_only(self) -> bool {
        matches!(self, Self::Name | Self::FullName | Self::File)
    }

    fn is_standard_or_object(self) -> bool {
        !matches!(self, Self::FontEntity)
    }

    fn is_skipped_in_merge_from(self) -> bool {
        self.is_object_only() || matches!(self, Self::FontEntity)
    }
}

fn copy_font_spec_value(font: Value) -> Value {
    let mut out = vec![Value::keyword(FONT_SPEC_TAG)];
    if let Some(fields) = font_value_fields(&font) {
        let mut i = 1;
        while i + 1 < fields.len() {
            let key = fields.at(i);
            let val = fields.at(i + 1);
            if !FontSpecPropKey::from_value(key).is_some_and(FontSpecPropKey::is_object_only) {
                out.push(key);
                out.push(val);
            }
            i += 2;
        }
    }
    Value::vector(out)
}

/// Mirrors GNU `merge_font_spec` (`src/font.c:4185-4208`):
/// - All standard slots (`0..FONT_EXTRA_INDEX`) come unconditionally from `from`
///   (even when `nil`, clearing any prior standard slots from `to`).
/// - Extra properties (`FONT_EXTRA_INDEX`, e.g. `:script`, `:lang`, `:otf`)
///   start from `to` and are overlaid by `from` (skipping `:font-entity`).
fn merge_font_spec_values(from: Value, to: Value) -> Value {
    let mut pairs: Vec<(Value, Value)> = Vec::new();

    // 1. Copy `to`'s extra properties (everything outside standard/object slots).
    if let Some(fields) = font_value_fields(&to) {
        let mut i = 1;
        while i + 1 < fields.len() {
            let key = fields.at(i);
            let val = fields.at(i + 1);
            if !FontSpecPropKey::from_value(key).is_some_and(FontSpecPropKey::is_standard_or_object)
            {
                pairs.push((key, val));
            }
            i += 2;
        }
    }

    // 2. Overlay all of `from`'s standard slots (excluding object-only fields)
    //    and `from`'s extra properties (excluding `:font-entity`).
    if let Some(fields) = font_value_fields(&from) {
        let mut i = 1;
        while i + 1 < fields.len() {
            let key = fields.at(i);
            let val = fields.at(i + 1);
            if FontSpecPropKey::from_value(key)
                .is_some_and(FontSpecPropKey::is_skipped_in_merge_from)
            {
                i += 2;
                continue;
            }
            let key_norm = key.as_bare_symbol_name().map(|s| s.trim_start_matches(':'));
            if let Some((_, existing)) = pairs.iter_mut().find(|(k, _)| {
                k.as_bare_symbol_name().map(|s| s.trim_start_matches(':')) == key_norm
            }) {
                *existing = val;
            } else {
                pairs.push((key, val));
            }
            i += 2;
        }
    }

    let mut out = Vec::with_capacity(1 + pairs.len() * 2);
    out.push(Value::keyword(FONT_SPEC_TAG));
    for (k, v) in pairs {
        out.push(k);
        out.push(v);
    }
    Value::vector(out)
}

/// Canonical face weight symbol name matching GNU `weight_table[i].names[0]`
/// (`src/font.c:69-82`, used by `FONT_WEIGHT_FOR_FACE`).
fn canonical_gnu_weight_symbol(weight: FontWeight) -> &'static str {
    match weight {
        FontWeight::Thin => "thin",
        FontWeight::UltraLight
        | FontWeight::Ultralight
        | FontWeight::ExtraLight
        | FontWeight::Extralight => "ultra-light",
        FontWeight::Light => "light",
        FontWeight::SemiLight | FontWeight::Semilight | FontWeight::Demilight => "semi-light",
        FontWeight::Regular | FontWeight::Normal | FontWeight::Unspecified | FontWeight::Book => {
            "regular"
        }
        FontWeight::Medium => "medium",
        FontWeight::SemiBold
        | FontWeight::Semibold
        | FontWeight::Demibold
        | FontWeight::DemiBold
        | FontWeight::Demi => "semi-bold",
        FontWeight::Bold => "bold",
        FontWeight::ExtraBold
        | FontWeight::Extrabold
        | FontWeight::UltraBold
        | FontWeight::Ultrabold => "extra-bold",
        FontWeight::Black | FontWeight::Heavy => "black",
        FontWeight::UltraHeavy | FontWeight::Ultraheavy => "ultra-heavy",
    }
}

/// Copy `spec` (or create an empty font-spec), optionally setting `:adstyle`
/// and/or dropping `:size`.
fn font_spec_with_updates(
    spec: Option<Value>,
    set_adstyle: Option<Value>,
    clear_size: bool,
) -> Value {
    let mut pairs: Vec<(Value, Value)> = Vec::new();
    if let Some(font) = spec
        && let Some(fields) = font_value_fields(&font)
    {
        let mut i = 1;
        while i + 1 < fields.len() {
            let key = fields.at(i);
            let val = fields.at(i + 1);
            let prop = FontSpecPropKey::from_value(key);
            let drop_key = prop.is_some_and(FontSpecPropKey::is_object_only)
                || (clear_size && prop == Some(FontSpecPropKey::Size));
            if !drop_key {
                pairs.push((key, val));
            }
            i += 2;
        }
    }
    if let Some(adstyle) = set_adstyle {
        if let Some((_, existing)) = pairs
            .iter_mut()
            .find(|(k, _)| FontSpecPropKey::from_value(*k) == Some(FontSpecPropKey::Adstyle))
        {
            *existing = adstyle;
        } else {
            pairs.push((Value::keyword(FontSpecPropKey::Adstyle.as_str()), adstyle));
        }
    }
    let mut out = Vec::with_capacity(1 + pairs.len() * 2);
    out.push(Value::keyword(FONT_SPEC_TAG));
    for (k, v) in pairs {
        out.push(k);
        out.push(v);
    }
    Value::vector(out)
}

/// Mirrors GNU `merge_face_vectors` lines `src/xfaces.c:2351-2383`:
/// - Promote `foundry`, `family`, canonicalized `weight`/`slant`/`width` from
///   `font` into `to`.
/// - Transfer `:adstyle` onto a copy of `to[Font]` when present.
/// - Clear only `:size` (not `:dpi`/`:spacing`/`:avgwidth`) on the font-spec.
fn apply_merged_font_spec_overrides(font: Value, to: LispFaceAttrVector, symbol_mode: SymbolMode) {
    let Some(fields) = font_value_fields(&font) else {
        return;
    };
    for (prop, attr) in [
        (FontSpecPropKey::Foundry, LFaceAttr::Foundry),
        (FontSpecPropKey::Family, LFaceAttr::Family),
    ] {
        if let Some(v) = font_vector_get_flexible(fields, prop.as_str())
            && !v.is_nil()
            && let Some(text) = font_value_text(&v)
        {
            to.set(attr, Value::string(text));
        }
    }
    if let Some(v) = font_vector_get_flexible(fields, FontSpecPropKey::Weight.as_str())
        && !v.is_nil()
    {
        let canonical = v
            .as_symbol_name(symbol_mode)
            .and_then(FontWeight::from_symbol)
            .map(|w| Value::symbol(canonical_gnu_weight_symbol(w)))
            .unwrap_or(v);
        to.set(LFaceAttr::Weight, canonical);
    }
    if let Some(v) = font_vector_get_flexible(fields, FontSpecPropKey::Slant.as_str())
        && !v.is_nil()
    {
        let canonical = v
            .as_symbol_name(symbol_mode)
            .and_then(FontSlant::from_symbol)
            .map(|s| Value::symbol(s.symbol_name()))
            .unwrap_or(v);
        to.set(LFaceAttr::Slant, canonical);
    }
    if let Some(v) = font_vector_get_flexible(fields, FontSpecPropKey::Width.as_str())
        && !v.is_nil()
    {
        let canonical = v
            .as_symbol_name(symbol_mode)
            .and_then(FontWidth::from_symbol)
            .map(|w| Value::symbol(w.symbol_name()))
            .unwrap_or(v);
        to.set(LFaceAttr::Width, canonical);
    }

    let adstyle =
        font_vector_get_flexible(fields, FontSpecPropKey::Adstyle.as_str()).filter(|v| !v.is_nil());
    let to_font = to.get(LFaceAttr::Font);
    if let Some(adstyle_val) = adstyle {
        // GNU `xfaces.c:2364-2382`: copy `to[Font]` (or allocate a fresh
        // font-spec) and transfer `:adstyle` BEFORE `ASET(font, FONT_SIZE_INDEX, Qnil)`
        // runs on the old `font` object, so `to[Font]` keeps its `:size`.
        let base = if is_font(&to_font) {
            Some(to_font)
        } else {
            None
        };
        to.set(
            LFaceAttr::Font,
            font_spec_with_updates(base, Some(adstyle_val), false),
        );
    } else if to_font == font {
        // GNU `xfaces.c:2382`: `ASET (font, FONT_SIZE_INDEX, Qnil)`.
        to.set(
            LFaceAttr::Font,
            font_spec_with_updates(Some(font), None, true),
        );
    }
}
