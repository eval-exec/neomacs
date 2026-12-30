//! GNU Emacs `xfaces.c` surface: face builtins, lface vectors, bootstrap vars.
//!
//! Owns the C-level face state (`face--new-frame-defaults`, the per-frame
//! face hash tables, created-face registries) plus the xfaces.c builtin
//! family: `internal-*-lisp-face*`, `face-attribute-relative-p`,
//! `merge-face-attribute`, `face-list`, `face-id`, `face-font`, the color
//! builtins, `x-load-color-file`, and the font-selection-order /
//! alternative-font alist setters. The face attribute *algebra* (the
//! `Face` value type, merge core, `FaceTable` derived cache) lives in
//! `crate::face`; font.c matching stays in `super::font`.

pub(crate) mod face_ref;
pub(crate) mod height;
pub mod realization;

use crate::emacs_core::xfaces::realization::XfacesRealizationInternalExt;
use crate::face::{LFACE_VECTOR_SIZE, LFaceAttr};
use crate::window::DisplayFrameExt;
#[cfg(test)]
use crate::window::DisplayFrameManagerExt;
pub(crate) use neovm_eval::emacs_core::eval::data::face_registry::{
    FaceAttrState, FontRegistryHandle,
};
use neovm_value::error::EvalResult;
use neovm_value::error::{expect_args, expect_max_args, expect_min_args};
use neovm_value::heap_registry::HeapRegistrySlot;
use neovm_value::intern::resolve_sym;
use neovm_value::symbol::CanonicalAccess;
use neovm_value::symbol::Obarray;
use neovm_value::value::{HashTableTest, Value, ValueKind, list_to_vec};

/// Register bootstrap variables owned by the face subsystem.
pub fn register_bootstrap_vars(obarray: &mut Obarray) {
    obarray.seed_value(
        "face--new-frame-defaults",
        bootstrap_face_new_frame_defaults_table(),
    );
    // GNU xfaces.c:7618 DEFVAR_LISP, so the variable is special from the
    // first Lisp form; seeding alone leaves the half-registered state.
    obarray.make_special("face--new-frame-defaults");
    stamp_face_id_properties(obarray);
    // xfaces.c:7624-7751 DEFVAR cluster, GNU C inits.
    obarray.define_special_variable("face-default-stipple", Value::string("gray3"));
    obarray.define_special_variable("tty-defined-color-alist", Value::NIL);
    obarray.seed_value("scalable-fonts-allowed", Value::NIL);
    // xfaces.c:7636 DEFVAR_LISP.
    obarray.make_special("scalable-fonts-allowed");
    obarray.define_special_variable("face-ignored-fonts", Value::NIL);
    obarray.define_special_variable("face-remapping-alist", Value::NIL);
    obarray.define_special_variable("face-font-rescale-alist", Value::NIL);
    obarray.define_int_variable("face-near-same-color-threshold", 30_000);
    obarray.define_special_variable("face-font-lax-matched-attributes", Value::T);
}

/// Backfill xfaces-owned bootstrap variables after loading a dump or partial
/// source bootstrap. GNU owns these in xfaces.c, so load/bootstrap glue should
/// delegate here instead of duplicating the values itself.
#[doc(hidden)]
pub fn ensure_startup_compat_variables(eval: &mut neovm_eval::emacs_core::eval::Context) {
    match eval
        .obarray()
        .canonical_value_by_name(CanonicalAccess::BOOTSTRAP, "face--new-frame-defaults")
    {
        Some(table) if table.is_hash_table() => seed_face_new_frame_defaults_table(table),
        _ => eval.set_variable(
            "face--new-frame-defaults",
            bootstrap_face_new_frame_defaults_table(),
        ),
    }
    // Establish the `face` id property alongside the registry seed above, now
    // that every defface has run and all faces are known. This is the startup
    // sync point that fixes `face-id` for bootstrap faces (see
    // stamp_face_id_properties).
    // SAFETY: stamping registry IDs writes only symbol properties; the helper
    // neither calls Lisp nor changes canonical function/debugger metadata.
    unsafe {
        eval.obarray_view_mut()
            .with_legacy_value_write(stamp_face_id_properties);
    }

    let defaults = [
        ("face-filters-always-match", Value::NIL),
        ("face-default-stipple", Value::string("gray3")),
        ("scalable-fonts-allowed", Value::NIL),
        ("face-ignored-fonts", Value::NIL),
        ("face-remapping-alist", Value::NIL),
        ("face-font-rescale-alist", Value::NIL),
        ("face-near-same-color-threshold", Value::fixnum(30_000)),
        ("face-font-lax-matched-attributes", Value::T),
    ];
    for (name, value) in defaults {
        if eval
            .obarray()
            .canonical_value_by_name(CanonicalAccess::BOOTSTRAP, name)
            .is_none()
        {
            eval.set_variable(name, value);
        }
    }

    // Rehydrate process-global alternative font family/registry tables from
    // the pdump-restored Lisp variables (`faces.el:150`, `xfaces.c:317, 323,
    // 5880, 5908`). GNU stores these in GC-rooted
    // `Vface_alternative_font_*_alist`, so they survive dumping; Neomacs holds
    // them in process-local statics that start empty after loading a dump
    // image. Never reset `FACE_ATTR_STATE` here:
    // `restore_created_faces_from_table` has already repopulated
    // `created_lisp_faces` for the dumped faces.
    rehydrate_alternative_font_alists(eval);
}

fn rehydrate_alternative_font_alists(eval: &mut neovm_eval::emacs_core::eval::Context) {
    if let Some(value) = eval
        .obarray()
        .canonical_value_by_name(CanonicalAccess::BOOTSTRAP, "face-font-family-alternatives")
    {
        let _ = apply_alternative_font_family_alist(eval, value);
    }
    if let Some(value) = eval.obarray().canonical_value_by_name(
        CanonicalAccess::BOOTSTRAP,
        "face-font-registry-alternatives",
    ) {
        let _ = apply_alternative_font_registry_alist(value);
    }
}

#[doc(hidden)]
pub fn builtin_frame_face_hash_table(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    crate::emacs_core::display::expect_args_range("frame--face-hash-table", &args, 0, 1)?;
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let frame_id = crate::emacs_core::window_cmds::resolve_frame_id_in_state(
        frames,
        &mut buffers,
        args.first(),
        crate::emacs_core::window_cmds::FrameDomain::Live,
    )?;

    Ok(eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| frame.face_hash_table())
        .unwrap_or(Value::hash_table(HashTableTest::Eq)))
}

#[doc(hidden)]
pub fn builtin_face_attributes_as_vector(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    crate::emacs_core::display::expect_args("face-attributes-as-vector", args, 1)?;
    let frame_id = eval.frame_manager().selected_frame().map(|frame| frame.id);
    Ok(face_ref::merge_face_ref_for_frame(eval, frame_id, args[0])?.value())
}

#[doc(hidden)]
pub fn init_frame_lisp_faces(frame: &mut crate::window::Frame) {
    let table = frame.face_hash_table();
    for face_name in all_defined_face_names_sorted_by_id_desc().iter() {
        insert_frame_face_hash_entry_if_absent(
            table,
            Value::from_sym_id(intern(face_name)),
            make_lisp_face_vector_for_frame(face_name.as_str()),
        );
    }
}

/// Stamp every defined face's numeric id onto its `face` symbol property, the
/// store that `face-id` / `(get FACE 'face)` read (faces.el `face-id`).
///
/// GNU assigns this property in `internal-make-lisp-face`, which `make-face`
/// invokes from its `(dolist (frame (frame-list)) ...)` loop. Neomacs registers
/// the standard faces during the bootstrap image build, before any frame
/// exists, so that loop is a no-op there and only the `face--new-frame-defaults`
/// registry entry (whose CAR holds the id) got populated -- leaving `face-id` to
/// signal "Not a face: nil" for every bootstrap face. Establishing the property
/// alongside the registry seed, from the same face set and id source
/// (`face_id_for_name`), keeps the entry and the id property from ever drifting.
pub(crate) fn stamp_face_id_properties(obarray: &mut Obarray) {
    for face_name in all_defined_face_names_sorted_by_id_desc().iter() {
        if let Some(face_id) = face_id_for_name(face_name.as_str()) {
            let _ = obarray.put_property(face_name.as_str(), "face", Value::fixnum(face_id));
        }
    }
}

pub(crate) fn seed_face_new_frame_defaults_table(table: Value) {
    let face_names = all_defined_face_names_sorted_by_id_desc();
    let face_entries: Vec<(Value, Value)> = face_names
        .iter()
        .filter_map(|face_name| {
            let face_id = face_id_for_name(face_name.as_str())?;
            Some((
                Value::from_sym_id(intern(face_name)),
                Value::cons(Value::fixnum(face_id), make_lisp_face_vector()),
            ))
        })
        .collect();

    for (key, value) in face_entries {
        insert_frame_face_hash_entry_if_absent(table, key, value);
    }
}

fn bootstrap_face_new_frame_defaults_table() -> Value {
    let table = Value::hash_table(HashTableTest::Eq);
    seed_face_new_frame_defaults_table(table);
    table
}

fn ensure_face_new_frame_defaults_entry_by_symbol(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    face: ResolvedFaceName,
) -> Option<Value> {
    let table = eval.builtin_var_value_by_name("face--new-frame-defaults")?;
    // The table is fully seeded once at bootstrap (`register_bootstrap_vars`)
    // and again at startup (`ensure_startup_compat_variables`). Re-seeding here
    // -- on every ensure/lookup -- rebuilt every face's cons + lface vector only
    // to discard them in `insert_..._if_absent`, an O(faces) allocation storm
    // that made `internal-lisp-face-p` the top self-time hotspot. A genuine miss
    // for the single requested face is still handled by the create-on-miss path
    // below, so dropping the blanket re-seed changes no results.
    let key = face.symbol();
    if let Some(entry) = lookup_frame_face_hash_entry(table, key) {
        return Some(entry);
    }

    let face_id = face_id_for_resolved(face)?;
    // Restore GNU's invariant that a known face carries its numeric id as the
    // `face` symbol property -- this is what `face-id` and `(get FACE 'face)`
    // read (faces.el `face-id`). GNU assigns it in `internal-make-lisp-face`,
    // invoked by `make-face`'s `(dolist (frame (frame-list)) ...)` loop. Neomacs
    // defines the standard faces during the bootstrap image build, before any
    // frame exists, so that loop is a no-op there and only the entry CAR held
    // the id. Stamp the property at the point the face first becomes known so
    // the id survives for bootstrap faces too, not just runtime `defface`s.
    // Key by `SymId` (`put_property_id`) so uninterned face symbols are never
    // interned into `obarray` (#1442).
    eval.obarray_mut()
        .put_property_id(face.id(), intern("face"), Value::fixnum(face_id))
        .ok();
    let entry = Value::cons(Value::fixnum(face_id), make_lisp_face_vector());
    upsert_frame_face_hash_entry(table, key, entry);
    Some(entry)
}

/// Remove a face's entry from `face--new-frame-defaults`.
///
/// The table is the canonical existence store that `internal-lisp-face-p`'s fast
/// path reads (via [`lookup_face_new_frame_defaults_vector`]). Every OTHER face
/// predicate decides existence from the known/created-face set
/// (`is_known_lisp_face_name` plus the created-face set). Those two stores must
/// agree, so any code that removes a face from the created-face set
/// (`clear_created_lisp_face`, e.g. on source unload) MUST also call this, or the
/// predicate would keep reporting a stale face (a hit short-circuits the
/// known-set gate). Keeping creation (`ensure_face_new_frame_defaults_entry`) and
/// removal here is the single source of truth for table membership.
#[doc(hidden)]
pub fn remove_face_new_frame_defaults_entry(
    eval: &neovm_eval::emacs_core::eval::Context,
    face_name: &str,
) {
    let Some(table) = eval.builtin_var_value_by_name("face--new-frame-defaults") else {
        return;
    };
    if table.is_hash_table() {
        // Face keys are plain interned symbols; symbols_with_pos is irrelevant.
        let _ = neovm_eval::emacs_core::builtins::collections::builtin_remhash_values(
            Value::from_sym_id(intern(face_name)),
            table,
            false,
        );
    }
}

#[cfg(test)]
pub(crate) fn face_new_frame_defaults_vector(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    face_name: &str,
) -> Option<Value> {
    face_new_frame_defaults_vector_by_symbol(eval, ResolvedFaceName(intern(face_name)))
}

fn face_new_frame_defaults_vector_by_symbol(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    face: ResolvedFaceName,
) -> Option<Value> {
    let entry = ensure_face_new_frame_defaults_entry_by_symbol(eval, face)?;
    if entry.is_cons() {
        Some(entry.cons_cdr())
    } else {
        None
    }
}

/// Pure, allocation-free read of the global `face--new-frame-defaults` table,
/// mirroring GNU's `lface_from_face_name` for the null-frame case: one
/// symbol-keyed hash lookup, no seeding and no create-on-miss. `key` must be an
/// already-interned symbol `Value`. Returns the lface vector (entry CDR), or
/// None when the face is absent. Callers that need create-on-miss (defface,
/// copy-face, make-lisp-face) use `face_new_frame_defaults_vector` instead.
pub(crate) fn lookup_face_new_frame_defaults_vector(
    eval: &neovm_eval::emacs_core::eval::Context,
    key: Value,
) -> Option<Value> {
    let table = eval.builtin_var_value_by_name("face--new-frame-defaults")?;
    let entry = lookup_frame_face_hash_entry(table, key)?;
    if entry.is_cons() {
        Some(entry.cons_cdr())
    } else {
        None
    }
}

pub(crate) fn lookup_frame_face_hash_entry(table: Value, key: Value) -> Option<Value> {
    if !table.is_hash_table()
        || !matches!(
            key.kind(),
            ValueKind::Nil | ValueKind::T | ValueKind::Symbol(_)
        )
    {
        return None;
    }
    let hash_table = table.as_hash_table()?;
    hash_table.get_value(key).copied()
}

fn insert_frame_face_hash_entry_if_absent(table: Value, key: Value, value: Value) {
    if lookup_frame_face_hash_entry(table, key).is_none() {
        upsert_frame_face_hash_entry(table, key, value);
    } else {
        let _ = table.with_hash_table_mut(|hash_table| {
            debug_assert!(
                matches!(
                    key.kind(),
                    ValueKind::Nil | ValueKind::T | ValueKind::Symbol(_)
                ),
                "face hash keys are symbols"
            );
            hash_table.replace_key_by_value(key);
        });
    }
}

pub(crate) fn upsert_frame_face_hash_entry(table: Value, key: Value, value: Value) {
    if !table.is_hash_table() {
        unreachable!("frame face hash table must be a hash table");
    };
    let _ = table.with_hash_table_mut(|hash_table| {
        assert!(
            matches!(
                key.kind(),
                ValueKind::Nil | ValueKind::T | ValueKind::Symbol(_)
            ),
            "face hash keys are symbols"
        );
        // Use the O(1) puthash-style upsert; `ensure_hash_key_iterable`'s
        // duplicate scan is O(n) and made face realisation O(n^2).
        hash_table.upsert_value_replacing_key(key, value);
    });
}

use rustc_hash::FxHashSet as HashSet;
use std::sync::{Arc, OnceLock};

use num_enum::{IntoPrimitive, TryFromPrimitive};
use strum::{EnumIter, EnumString, IntoEnumIterator, IntoStaticStr};

use super::font::{
    FONT_SPEC_TAG, FrameFontRealization, default_face_font_attr_affects_frame_font,
    font_name_value, font_spec_from_name, font_string_text, font_value_fields, font_value_text,
    font_vector_get_flexible, frame_device_designator_p, frame_id_from_designator,
    frame_parameter_for_face_attribute, is_font, is_font_entity, is_font_spec,
    live_frame_designator_in_state, live_frame_font_attribute_fallback,
    publish_face_attribute_to_frame_parameter, realized_face_font_object,
    replace_alternative_font_family_alist, replace_alternative_font_registry_alist,
    resolve_font_match, sync_live_default_face_font_state,
};
use neovm_value::error::{Flow, LispCondition, signal, signal_error_with_arg};

use crate::face::realization::FrameFaceClass;
use crate::face::{
    BoxStyle, Face as RuntimeFace, FaceRemapping, FontSlant, FontWeight, FontWidth, LFACE_ATTRS,
    UnderlineStyle,
};
use crate::window::{FrameId, FrameManager, FrameParam};
use neomacs_display_protocol::TerminalColor;
use neovm_value::intern::SymId;
use neovm_value::intern::WellKnown;
use neovm_value::intern::intern;

// ===========================================================================
// Face builtins (pure)
// ===========================================================================

/// Lisp face IDs assigned during GNU Emacs `-Q` loadup.
///
/// These IDs are the symbol `face` property returned by `(face-id FACE)`.
/// They are distinct from GNU's realized display-cache `enum face_id`.
#[repr(i64)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    EnumIter,
    EnumString,
    IntoPrimitive,
    IntoStaticStr,
    TryFromPrimitive,
)]
#[strum(serialize_all = "kebab-case")]
enum GnuBootstrapLispFaceId {
    Default = 0,
    Bold = 1,
    Italic = 2,
    BoldItalic = 3,
    Underline = 4,
    FixedPitch = 5,
    FixedPitchSerif = 6,
    VariablePitch = 7,
    VariablePitchText = 8,
    Shadow = 9,
    Link = 10,
    LinkVisited = 11,
    Highlight = 12,
    Region = 13,
    SecondarySelection = 14,
    TrailingWhitespace = 15,
    LineNumber = 16,
    LineNumberCurrentLine = 17,
    LineNumberMajorTick = 18,
    LineNumberMinorTick = 19,
    FillColumnIndicator = 20,
    EscapeGlyph = 21,
    Homoglyph = 22,
    NobreakSpace = 23,
    NobreakHyphen = 24,
    ModeLine = 25,
    ModeLineActive = 26,
    ModeLineInactive = 27,
    ModeLineHighlight = 28,
    ModeLineEmphasis = 29,
    ModeLineBufferId = 30,
    HeaderLine = 31,
    HeaderLineHighlight = 32,
    HeaderLineActive = 33,
    HeaderLineInactive = 34,
    VerticalBorder = 35,
    WindowDivider = 36,
    WindowDividerFirstPixel = 37,
    WindowDividerLastPixel = 38,
    InternalBorder = 39,
    ChildFrameBorder = 40,
    MinibufferPrompt = 41,
    Margin = 42,
    Fringe = 43,
    ScrollBar = 44,
    Border = 45,
    Cursor = 46,
    Mouse = 47,
    ToolBar = 48,
    TabBar = 49,
    TabLine = 50,
    TabLineActive = 51,
    TabLineInactive = 52,
    Menu = 53,
    HelpArgumentName = 54,
    HelpKeyBinding = 55,
    GlyphlessChar = 56,
    Error = 57,
    Warning = 58,
    Success = 59,
    ReadMultipleChoiceFace = 60,
    TtyMenuEnabledFace = 61,
    TtyMenuDisabledFace = 62,
    TtyMenuSelectedFace = 63,
    ShowParenMatch = 64,
    ShowParenMatchExpression = 65,
    ShowParenMismatch = 66,
    Button = 67,
    AbbrevTableName = 68,
    HelpForHelpHeader = 69,
    ConfusinglyReordered = 70,
    NextError = 71,
    NextErrorMessage = 72,
    SeparatorLine = 73,
    BlinkMatchingParenOffscreen = 74,
    CompletionsGroupTitle = 75,
    CompletionsGroupSeparator = 76,
    CompletionsAnnotations = 77,
    CompletionsHighlight = 78,
    CompletionsFirstDifference = 79,
    CompletionsCommonPart = 80,
    MinibufferNonselected = 81,
    FontLockCommentFace = 82,
    FontLockCommentDelimiterFace = 83,
    FontLockStringFace = 84,
    FontLockDocFace = 85,
    FontLockDocMarkupFace = 86,
    FontLockKeywordFace = 87,
    FontLockBuiltinFace = 88,
    FontLockFunctionNameFace = 89,
    FontLockFunctionCallFace = 90,
    FontLockVariableNameFace = 91,
    FontLockVariableUseFace = 92,
    FontLockTypeFace = 93,
    FontLockConstantFace = 94,
    FontLockWarningFace = 95,
    FontLockNegationCharFace = 96,
    FontLockPreprocessorFace = 97,
    FontLockRegexpFace = 98,
    FontLockRegexpGroupingBackslash = 99,
    FontLockRegexpGroupingConstruct = 100,
    FontLockEscapeFace = 101,
    FontLockNumberFace = 102,
    FontLockOperatorFace = 103,
    FontLockPropertyNameFace = 104,
    FontLockPropertyUseFace = 105,
    FontLockPunctuationFace = 106,
    FontLockBracketFace = 107,
    FontLockDelimiterFace = 108,
    FontLockMiscPunctuationFace = 109,
    MouseDragAndDropRegion = 110,
    Isearch = 111,
    IsearchFail = 112,
    LazyHighlight = 113,
    #[strum(to_string = "isearch-group-1")]
    IsearchGroup1 = 114,
    #[strum(to_string = "isearch-group-2")]
    IsearchGroup2 = 115,
    FileNameShadow = 116,
    TabBarTab = 117,
    TabBarTabInactive = 118,
    TabBarTabGroupCurrent = 119,
    TabBarTabGroupInactive = 120,
    TabBarTabUngrouped = 121,
    TabBarTabHighlight = 122,
    QueryReplace = 123,
    Match = 124,
    TabulatedListFakeHeader = 125,
    BufferMenuBuffer = 126,
    // GNU's NS build loads `term/ns-win' between `buff-menu' and `elisp-mode'
    // (lisp/loadup.el:289-372), so its extra face moves every later ID up by
    // one there. The variants below therefore take implicit discriminants.
    #[cfg(target_os = "macos")]
    NsWorkingTextFace,
    ElispSymbolAtMouse,
    ElispFreeVariable,
    ElispSpecialVariableDeclaration,
    ElispCondition,
    ElispMajorModeName,
    ElispFace,
    ElispSymbolRole,
    ElispSymbolRoleDefinition,
    ElispFunction,
    ElispNonLocalExit,
    ElispUnknownCall,
    ElispMacro,
    ElispSpecialForm,
    ElispThrowTag,
    ElispFeature,
    ElispRx,
    ElispTheme,
    ElispBindingVariable,
    ElispBoundVariable,
    ElispShadowingVariable,
    ElispShadowedVariable,
    ElispVariableAtPoint,
    ElispWarningType,
    ElispFunctionPropertyDeclaration,
    ElispThing,
    ElispSlot,
    ElispWidgetType,
    ElispType,
    ElispGroup,
    ElispNnooBackend,
    ElispAmpersand,
    ElispConstant,
    ElispDefun,
    ElispDefmacro,
    ElispDefvar,
    ElispDefface,
    ElispIcon,
    ElispDeficon,
    ElispOclosure,
    ElispDefoclosure,
    ElispCoding,
    ElispDefcoding,
    ElispCharset,
    ElispDefcharset,
    ElispCompletionCategory,
    ElispCompletionCategoryDefinition,
    VcStateBase,
    VcUpToDateState,
    VcNeedsUpdateState,
    VcLockedState,
    VcLocallyAddedState,
    VcConflictState,
    VcRemovedState,
    VcMissingState,
    VcEditedState,
    VcIgnoredState,
    ElispShorthandFontLockFace,
    EldocHighlightFunctionArgument,
    Tooltip,
}

const GNU_BOOTSTRAP_LISP_FACES: &[GnuBootstrapLispFaceId] = &[
    GnuBootstrapLispFaceId::Default,
    GnuBootstrapLispFaceId::Bold,
    GnuBootstrapLispFaceId::Italic,
    GnuBootstrapLispFaceId::BoldItalic,
    GnuBootstrapLispFaceId::Underline,
    GnuBootstrapLispFaceId::FixedPitch,
    GnuBootstrapLispFaceId::FixedPitchSerif,
    GnuBootstrapLispFaceId::VariablePitch,
    GnuBootstrapLispFaceId::VariablePitchText,
    GnuBootstrapLispFaceId::Shadow,
    GnuBootstrapLispFaceId::Link,
    GnuBootstrapLispFaceId::LinkVisited,
    GnuBootstrapLispFaceId::Highlight,
    GnuBootstrapLispFaceId::Region,
    GnuBootstrapLispFaceId::SecondarySelection,
    GnuBootstrapLispFaceId::TrailingWhitespace,
    GnuBootstrapLispFaceId::LineNumber,
    GnuBootstrapLispFaceId::LineNumberCurrentLine,
    GnuBootstrapLispFaceId::LineNumberMajorTick,
    GnuBootstrapLispFaceId::LineNumberMinorTick,
    GnuBootstrapLispFaceId::FillColumnIndicator,
    GnuBootstrapLispFaceId::EscapeGlyph,
    GnuBootstrapLispFaceId::Homoglyph,
    GnuBootstrapLispFaceId::NobreakSpace,
    GnuBootstrapLispFaceId::NobreakHyphen,
    GnuBootstrapLispFaceId::ModeLine,
    GnuBootstrapLispFaceId::ModeLineActive,
    GnuBootstrapLispFaceId::ModeLineInactive,
    GnuBootstrapLispFaceId::ModeLineHighlight,
    GnuBootstrapLispFaceId::ModeLineEmphasis,
    GnuBootstrapLispFaceId::ModeLineBufferId,
    GnuBootstrapLispFaceId::HeaderLine,
    GnuBootstrapLispFaceId::HeaderLineHighlight,
    GnuBootstrapLispFaceId::HeaderLineActive,
    GnuBootstrapLispFaceId::HeaderLineInactive,
    GnuBootstrapLispFaceId::VerticalBorder,
    GnuBootstrapLispFaceId::WindowDivider,
    GnuBootstrapLispFaceId::WindowDividerFirstPixel,
    GnuBootstrapLispFaceId::WindowDividerLastPixel,
    GnuBootstrapLispFaceId::InternalBorder,
    GnuBootstrapLispFaceId::ChildFrameBorder,
    GnuBootstrapLispFaceId::MinibufferPrompt,
    GnuBootstrapLispFaceId::Margin,
    GnuBootstrapLispFaceId::Fringe,
    GnuBootstrapLispFaceId::ScrollBar,
    GnuBootstrapLispFaceId::Border,
    GnuBootstrapLispFaceId::Cursor,
    GnuBootstrapLispFaceId::Mouse,
    GnuBootstrapLispFaceId::ToolBar,
    GnuBootstrapLispFaceId::TabBar,
    GnuBootstrapLispFaceId::TabLine,
    GnuBootstrapLispFaceId::TabLineActive,
    GnuBootstrapLispFaceId::TabLineInactive,
    GnuBootstrapLispFaceId::Menu,
    GnuBootstrapLispFaceId::HelpArgumentName,
    GnuBootstrapLispFaceId::HelpKeyBinding,
    GnuBootstrapLispFaceId::GlyphlessChar,
    GnuBootstrapLispFaceId::Error,
    GnuBootstrapLispFaceId::Warning,
    GnuBootstrapLispFaceId::Success,
    GnuBootstrapLispFaceId::ReadMultipleChoiceFace,
    GnuBootstrapLispFaceId::TtyMenuEnabledFace,
    GnuBootstrapLispFaceId::TtyMenuDisabledFace,
    GnuBootstrapLispFaceId::TtyMenuSelectedFace,
    GnuBootstrapLispFaceId::ShowParenMatch,
    GnuBootstrapLispFaceId::ShowParenMatchExpression,
    GnuBootstrapLispFaceId::ShowParenMismatch,
    GnuBootstrapLispFaceId::Button,
    GnuBootstrapLispFaceId::AbbrevTableName,
    GnuBootstrapLispFaceId::HelpForHelpHeader,
    GnuBootstrapLispFaceId::ConfusinglyReordered,
    GnuBootstrapLispFaceId::NextError,
    GnuBootstrapLispFaceId::NextErrorMessage,
    GnuBootstrapLispFaceId::SeparatorLine,
    GnuBootstrapLispFaceId::BlinkMatchingParenOffscreen,
    GnuBootstrapLispFaceId::CompletionsGroupTitle,
    GnuBootstrapLispFaceId::CompletionsGroupSeparator,
    GnuBootstrapLispFaceId::CompletionsAnnotations,
    GnuBootstrapLispFaceId::CompletionsHighlight,
    GnuBootstrapLispFaceId::CompletionsFirstDifference,
    GnuBootstrapLispFaceId::CompletionsCommonPart,
    GnuBootstrapLispFaceId::MinibufferNonselected,
    GnuBootstrapLispFaceId::FontLockCommentFace,
    GnuBootstrapLispFaceId::FontLockCommentDelimiterFace,
    GnuBootstrapLispFaceId::FontLockStringFace,
    GnuBootstrapLispFaceId::FontLockDocFace,
    GnuBootstrapLispFaceId::FontLockDocMarkupFace,
    GnuBootstrapLispFaceId::FontLockKeywordFace,
    GnuBootstrapLispFaceId::FontLockBuiltinFace,
    GnuBootstrapLispFaceId::FontLockFunctionNameFace,
    GnuBootstrapLispFaceId::FontLockFunctionCallFace,
    GnuBootstrapLispFaceId::FontLockVariableNameFace,
    GnuBootstrapLispFaceId::FontLockVariableUseFace,
    GnuBootstrapLispFaceId::FontLockTypeFace,
    GnuBootstrapLispFaceId::FontLockConstantFace,
    GnuBootstrapLispFaceId::FontLockWarningFace,
    GnuBootstrapLispFaceId::FontLockNegationCharFace,
    GnuBootstrapLispFaceId::FontLockPreprocessorFace,
    GnuBootstrapLispFaceId::FontLockRegexpFace,
    GnuBootstrapLispFaceId::FontLockRegexpGroupingBackslash,
    GnuBootstrapLispFaceId::FontLockRegexpGroupingConstruct,
    GnuBootstrapLispFaceId::FontLockEscapeFace,
    GnuBootstrapLispFaceId::FontLockNumberFace,
    GnuBootstrapLispFaceId::FontLockOperatorFace,
    GnuBootstrapLispFaceId::FontLockPropertyNameFace,
    GnuBootstrapLispFaceId::FontLockPropertyUseFace,
    GnuBootstrapLispFaceId::FontLockPunctuationFace,
    GnuBootstrapLispFaceId::FontLockBracketFace,
    GnuBootstrapLispFaceId::FontLockDelimiterFace,
    GnuBootstrapLispFaceId::FontLockMiscPunctuationFace,
    GnuBootstrapLispFaceId::MouseDragAndDropRegion,
    GnuBootstrapLispFaceId::Isearch,
    GnuBootstrapLispFaceId::IsearchFail,
    GnuBootstrapLispFaceId::LazyHighlight,
    GnuBootstrapLispFaceId::IsearchGroup1,
    GnuBootstrapLispFaceId::IsearchGroup2,
    GnuBootstrapLispFaceId::FileNameShadow,
    GnuBootstrapLispFaceId::TabBarTab,
    GnuBootstrapLispFaceId::TabBarTabInactive,
    GnuBootstrapLispFaceId::TabBarTabGroupCurrent,
    GnuBootstrapLispFaceId::TabBarTabGroupInactive,
    GnuBootstrapLispFaceId::TabBarTabUngrouped,
    GnuBootstrapLispFaceId::TabBarTabHighlight,
    GnuBootstrapLispFaceId::QueryReplace,
    GnuBootstrapLispFaceId::Match,
    GnuBootstrapLispFaceId::TabulatedListFakeHeader,
    GnuBootstrapLispFaceId::BufferMenuBuffer,
    #[cfg(target_os = "macos")]
    GnuBootstrapLispFaceId::NsWorkingTextFace,
    GnuBootstrapLispFaceId::ElispSymbolAtMouse,
    GnuBootstrapLispFaceId::ElispFreeVariable,
    GnuBootstrapLispFaceId::ElispSpecialVariableDeclaration,
    GnuBootstrapLispFaceId::ElispCondition,
    GnuBootstrapLispFaceId::ElispMajorModeName,
    GnuBootstrapLispFaceId::ElispFace,
    GnuBootstrapLispFaceId::ElispSymbolRole,
    GnuBootstrapLispFaceId::ElispSymbolRoleDefinition,
    GnuBootstrapLispFaceId::ElispFunction,
    GnuBootstrapLispFaceId::ElispNonLocalExit,
    GnuBootstrapLispFaceId::ElispUnknownCall,
    GnuBootstrapLispFaceId::ElispMacro,
    GnuBootstrapLispFaceId::ElispSpecialForm,
    GnuBootstrapLispFaceId::ElispThrowTag,
    GnuBootstrapLispFaceId::ElispFeature,
    GnuBootstrapLispFaceId::ElispRx,
    GnuBootstrapLispFaceId::ElispTheme,
    GnuBootstrapLispFaceId::ElispBindingVariable,
    GnuBootstrapLispFaceId::ElispBoundVariable,
    GnuBootstrapLispFaceId::ElispShadowingVariable,
    GnuBootstrapLispFaceId::ElispShadowedVariable,
    GnuBootstrapLispFaceId::ElispVariableAtPoint,
    GnuBootstrapLispFaceId::ElispWarningType,
    GnuBootstrapLispFaceId::ElispFunctionPropertyDeclaration,
    GnuBootstrapLispFaceId::ElispThing,
    GnuBootstrapLispFaceId::ElispSlot,
    GnuBootstrapLispFaceId::ElispWidgetType,
    GnuBootstrapLispFaceId::ElispType,
    GnuBootstrapLispFaceId::ElispGroup,
    GnuBootstrapLispFaceId::ElispNnooBackend,
    GnuBootstrapLispFaceId::ElispAmpersand,
    GnuBootstrapLispFaceId::ElispConstant,
    GnuBootstrapLispFaceId::ElispDefun,
    GnuBootstrapLispFaceId::ElispDefmacro,
    GnuBootstrapLispFaceId::ElispDefvar,
    GnuBootstrapLispFaceId::ElispDefface,
    GnuBootstrapLispFaceId::ElispIcon,
    GnuBootstrapLispFaceId::ElispDeficon,
    GnuBootstrapLispFaceId::ElispOclosure,
    GnuBootstrapLispFaceId::ElispDefoclosure,
    GnuBootstrapLispFaceId::ElispCoding,
    GnuBootstrapLispFaceId::ElispDefcoding,
    GnuBootstrapLispFaceId::ElispCharset,
    GnuBootstrapLispFaceId::ElispDefcharset,
    GnuBootstrapLispFaceId::ElispCompletionCategory,
    GnuBootstrapLispFaceId::ElispCompletionCategoryDefinition,
    GnuBootstrapLispFaceId::VcStateBase,
    GnuBootstrapLispFaceId::VcUpToDateState,
    GnuBootstrapLispFaceId::VcNeedsUpdateState,
    GnuBootstrapLispFaceId::VcLockedState,
    GnuBootstrapLispFaceId::VcLocallyAddedState,
    GnuBootstrapLispFaceId::VcConflictState,
    GnuBootstrapLispFaceId::VcRemovedState,
    GnuBootstrapLispFaceId::VcMissingState,
    GnuBootstrapLispFaceId::VcEditedState,
    GnuBootstrapLispFaceId::VcIgnoredState,
    GnuBootstrapLispFaceId::ElispShorthandFontLockFace,
    GnuBootstrapLispFaceId::EldocHighlightFunctionArgument,
    GnuBootstrapLispFaceId::Tooltip,
];

const _: () = assert!(
    GNU_BOOTSTRAP_LISP_FACES.len()
        == neovm_eval::emacs_core::eval::data::face_registry::FIRST_DYNAMIC_FACE_ID as usize,
    "GNU_BOOTSTRAP_LISP_FACES.len() must equal FIRST_DYNAMIC_FACE_ID"
);

impl GnuBootstrapLispFaceId {
    fn from_name(name: &str) -> Option<Self> {
        // `name.parse()` (strum `FromStr`) is a linear scan over all ~183
        // variants.  Doom sets hundreds of mostly-non-builtin faces, so every
        // lookup scanned -- and failed -- the whole list (a startup hot spot).
        // Build the name->variant map once and look up in O(1).
        static BY_NAME: OnceLock<rustc_hash::FxHashMap<&'static str, GnuBootstrapLispFaceId>> =
            OnceLock::new();
        BY_NAME
            .get_or_init(|| {
                GnuBootstrapLispFaceId::iter()
                    .map(|variant| (<&'static str>::from(variant), variant))
                    .collect()
            })
            .get(name)
            .copied()
    }

    fn id(self) -> i64 {
        self.into()
    }

    fn name(self) -> &'static str {
        self.into()
    }
}

fn is_known_lisp_face_name(name: &str) -> bool {
    GnuBootstrapLispFaceId::from_name(name).is_some()
}

fn known_face_id(name: &str) -> Option<i64> {
    GnuBootstrapLispFaceId::from_name(name).map(GnuBootstrapLispFaceId::id)
}

const LISP_FACE_VECTOR_LEN: usize = LFACE_VECTOR_SIZE;

#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumString, strum::IntoStaticStr)]
#[strum(prefix = ":", serialize_all = "kebab-case")]
enum SetFaceAttrAlias {
    Bold,
    Italic,
}

impl SetFaceAttrAlias {
    #[cfg(test)]
    fn from_keyword(name: &str) -> Option<Self> {
        name.strip_prefix(':')?.parse().ok()
    }

    fn keyword(self) -> &'static str {
        self.into()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SetFaceAttr {
    LFace(LFaceAttr),
    Alias(SetFaceAttrAlias),
}

fn valid_face_weight_symbol(name: &str) -> bool {
    FontWeight::from_symbol(name).is_some()
}

fn valid_face_slant_symbol(name: &str) -> bool {
    FontSlant::from_symbol(name).is_some()
}

fn valid_face_width_symbol(name: &str) -> bool {
    FontWidth::from_symbol(name).is_some()
}

fn non_empty_lisp_string(value: Value) -> bool {
    value
        .as_lisp_string()
        .is_some_and(|string| !string.is_empty())
}

fn valid_face_underline_value(value: Value, mode: neovm_value::tagged::SymbolMode) -> bool {
    if value.is_nil() || value == Value::T {
        return true;
    }
    if matches!(value.kind(), ValueKind::String) {
        return non_empty_lisp_string(value);
    }
    if !value.is_cons() {
        return false;
    }

    let mut list = value;
    while list.is_cons() {
        let key = list.cons_car();
        if key.is_nil() {
            break;
        }
        list = list.cons_cdr();
        let val = if list.is_cons() {
            let value = list.cons_car();
            list = list.cons_cdr();
            value
        } else {
            Value::NIL
        };

        // GNU xfaces.c:3396-3416 compares these keywords and style symbols with EQ.
        if key.is_nil() || (val.is_nil() && !face_id_eq(key, position_kw_id(), mode)) {
            return false;
        }
        if face_id_eq(key, color_kw_id(), mode)
            && !(face_id_eq(val, WellKnown::ForegroundColor.id(), mode)
                || non_empty_lisp_string(val))
        {
            return false;
        }
        if face_id_eq(key, style_kw_id(), mode) && eq_underline_style(val, mode).is_none() {
            return false;
        }
    }
    true
}

fn valid_box_line_width(value: Value) -> bool {
    if let Some(width) = value.as_fixnum() {
        return width != 0;
    }
    value.is_cons()
        && value.cons_car().as_fixnum().is_some_and(|width| width != 0)
        && value.cons_cdr().as_fixnum().is_some_and(|width| width != 0)
}

fn valid_face_box_value(value: Value, mode: neovm_value::tagged::SymbolMode) -> bool {
    if value == Value::T || value.is_nil() {
        return true;
    }
    if let Some(width) = value.as_fixnum() {
        return width != 0;
    }
    if matches!(value.kind(), ValueKind::String) {
        return non_empty_lisp_string(value);
    }
    if value.is_cons() && value.cons_car().is_fixnum() && value.cons_cdr().is_fixnum() {
        return true;
    }
    if !value.is_cons() {
        return false;
    }

    let mut list = value;
    while !list.is_nil() {
        if !list.is_cons() {
            return false;
        }
        let key = list.cons_car();
        list = list.cons_cdr();
        if !list.is_cons() {
            return false;
        }
        let val = list.cons_car();
        list = list.cons_cdr();

        // GNU xfaces.c:3496-3518 compares box plist keys and styles with EQ.
        if face_id_eq(key, line_width_kw_id(), mode) {
            if !valid_box_line_width(val) {
                return false;
            }
        } else if face_id_eq(key, color_kw_id(), mode) {
            if !val.is_nil() && !non_empty_lisp_string(val) {
                return false;
            }
        } else if face_id_eq(key, style_kw_id(), mode) {
            if !val.is_nil() && eq_box_style(val, mode).is_none() {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

thread_local! {
    // Context owns the handle; this slot selects its state at activation.
    static FACE_ATTR_STATE: HeapRegistrySlot<FaceAttrState> =
        HeapRegistrySlot::new(FaceAttrState::default());
}

mod font_detach;
#[doc(hidden)]
pub use font_detach::detach_font_registry;

/// Invalidate the cached face-name list after the defined-face set changes.
fn bump_face_set_generation() {
    FACE_ATTR_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        state.face_set_generation = state.face_set_generation.wrapping_add(1);
    });
}

fn face_symbol_id(name: &str) -> SymId {
    intern(name)
}

fn face_attr_id(name: &str) -> SymId {
    intern(name)
}

#[doc(hidden)]
pub fn clear_font_cache_state() {
    FACE_ATTR_STATE.with(|slot| slot.reset(FaceAttrState::default()));
}

#[doc(hidden)]
pub fn current_font_registry_handle() -> FontRegistryHandle {
    FACE_ATTR_STATE.with(HeapRegistrySlot::current)
}

#[doc(hidden)]
pub fn install_font_registry_handle(handle: &FontRegistryHandle) {
    FACE_ATTR_STATE.with(|slot| slot.install(handle));
}

fn is_created_lisp_face(name: &str) -> bool {
    is_created_lisp_face_id(face_symbol_id(name))
}

fn is_created_lisp_face_id(id: SymId) -> bool {
    FACE_ATTR_STATE.with(|slot| slot.borrow().created_lisp_faces.contains(&id))
}

/// Restore the created-face set from an evaluator's face table.
/// Called after pdump load to re-populate the thread-local face name set
/// that was lost during serialization.
#[doc(hidden)]
pub fn restore_created_faces_from_table(face_names: &[String]) {
    FACE_ATTR_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        let set = &mut state.created_lisp_faces;
        for name in face_names {
            if !is_known_lisp_face_name(name) {
                set.insert(face_symbol_id(name));
            }
        }
    });
    bump_face_set_generation();
}

fn mark_created_lisp_face_id(id: SymId, name: &str) {
    let inserted = FACE_ATTR_STATE.with(|slot| slot.borrow_mut().created_lisp_faces.insert(id));
    if inserted {
        ensure_dynamic_face_id_by_sym(id, name);
        bump_face_set_generation();
    }
}

#[doc(hidden)]
pub fn ensure_lisp_face_id_property(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    face_name: &str,
) -> Result<(), Flow> {
    ensure_lisp_face_id_property_by_symbol(eval, ResolvedFaceName(intern(face_name)))
}

fn ensure_lisp_face_id_property_by_symbol(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    face: ResolvedFaceName,
) -> Result<(), Flow> {
    ensure_dynamic_face_id_by_sym(face.id(), face.name());
    if let Some(face_id) = face_id_for_resolved(face) {
        eval.obarray_mut()
            .put_property_id(face.id(), intern("face"), Value::fixnum(face_id))?;
    }
    Ok(())
}

fn ensure_dynamic_face_id(name: &str) {
    ensure_dynamic_face_id_by_sym(face_symbol_id(name), name);
}

fn ensure_dynamic_face_id_by_sym(face: SymId, name: &str) {
    if neovm_value::intern::is_canonical_id(face) && known_face_id(name).is_some() {
        return;
    }
    FACE_ATTR_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        if !state.created_face_ids.contains_key(&face) {
            let id = state.next_created_face_id;
            state.created_face_ids.insert(face, id);
            state.next_created_face_id += 1;
        }
    });
}

fn dynamic_face_id(name: &str) -> Option<i64> {
    dynamic_face_id_by_sym(face_symbol_id(name))
}

fn dynamic_face_id_by_sym(face: SymId) -> Option<i64> {
    FACE_ATTR_STATE.with(|slot| slot.borrow().created_face_ids.get(&face).copied())
}

fn face_id_for_resolved(face: ResolvedFaceName) -> Option<i64> {
    if face.is_canonical()
        && let Some(id) = known_face_id(face.name())
    {
        return Some(id);
    }
    if face.is_canonical() && is_known_lisp_face_name(face.name()) {
        ensure_dynamic_face_id_by_sym(face.id(), face.name());
    }
    dynamic_face_id_by_sym(face.id())
}

pub(crate) fn face_id_for_name(name: &str) -> Option<i64> {
    if let Some(id) = known_face_id(name) {
        return Some(id);
    }
    if is_known_lisp_face_name(name) {
        ensure_dynamic_face_id(name);
    }
    dynamic_face_id(name)
}

pub(crate) fn all_defined_face_names_sorted_by_id_desc() -> Arc<[String]> {
    if let Some(cached) = FACE_ATTR_STATE.with(|slot| {
        let state = slot.borrow();
        state
            .face_name_list_cache
            .as_ref()
            .filter(|(generation, _)| *generation == state.face_set_generation)
            .map(|(_, names)| Arc::clone(names))
    }) {
        return cached;
    }

    let names: Arc<[String]> = Arc::from(compute_face_names_sorted_by_id_desc());
    FACE_ATTR_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        state.face_name_list_cache = Some((state.face_set_generation, Arc::clone(&names)));
    });
    names
}

fn compute_face_names_sorted_by_id_desc() -> Vec<String> {
    // Dedup by interned symbol id (O(n)) rather than a linear string scan
    // (O(n^2)).  Bootstrap and created faces share the global obarray, so equal
    // names map to the same `SymId`.
    let mut seen: HashSet<SymId> = HashSet::default();
    let mut names: Vec<String> = Vec::new();
    for face in GNU_BOOTSTRAP_LISP_FACES.iter() {
        let name = face.name();
        if seen.insert(face_symbol_id(name)) {
            names.push(name.to_string());
        }
    }
    FACE_ATTR_STATE.with(|slot| {
        for symbol in slot.borrow().created_lisp_faces.iter() {
            if seen.insert(*symbol) {
                names.push(resolve_sym(*symbol).to_string());
            }
        }
    });
    // Decorate-sort-undecorate: resolve each face id once (O(n)) instead of
    // inside the comparator (O(n log n) `face_id_for_name` lookups, which
    // dominated the face path in the startup profile).
    let mut keyed: Vec<(i64, String)> = names
        .into_iter()
        .map(|name| (face_id_for_name(&name).unwrap_or(i64::MAX), name))
        .collect();
    keyed.sort_by(|(left_id, left_name), (right_id, right_name)| {
        right_id
            .cmp(left_id)
            .then_with(|| left_name.cmp(right_name))
    });
    keyed.into_iter().map(|(_, name)| name).collect()
}

fn is_selected_created_lisp_face_id(id: SymId) -> bool {
    FACE_ATTR_STATE.with(|slot| slot.borrow().selected_created.contains(&id))
}

fn mark_selected_created_lisp_face_id(id: SymId) {
    FACE_ATTR_STATE.with(|slot| {
        slot.borrow_mut().selected_created.insert(id);
    });
}

fn face_exists_for_domain(name: ResolvedFaceName, defaults_frame: bool) -> bool {
    face_exists_for_domain_id(name.0, name.name(), defaults_frame)
}

/// [`face_exists_for_domain`] for callers that already hold the face's
/// interned id (the attribute setter runs this several times per call; the
/// registries are id-keyed, so only the static known-name map needs `name`).
fn face_exists_for_domain_id(id: SymId, name: &str, defaults_frame: bool) -> bool {
    if neovm_value::intern::is_canonical_id(id) && is_known_lisp_face_name(name) {
        return true;
    }
    // A face created via defface/internal-make-lisp-face exists for all
    // domains. GNU Emacs uses a single hash table for face lookup —
    // there is no distinction between "defaults" and "selected" existence.
    if is_created_lisp_face_id(id) {
        return true;
    }
    if !defaults_frame {
        is_selected_created_lisp_face_id(id)
    } else {
        false
    }
}

fn get_face_override(face_name: &str, attr: LFaceAttr, defaults_frame: bool) -> Option<Value> {
    get_face_override_id(face_symbol_id(face_name), attr, defaults_frame)
}

fn get_face_override_id(face: SymId, attr: LFaceAttr, defaults_frame: bool) -> Option<Value> {
    FACE_ATTR_STATE.with(|slot| {
        let state = slot.borrow();
        let map = if defaults_frame {
            &state.defaults_overrides
        } else {
            &state.selected_overrides
        };
        map.get(&face).and_then(|attrs| attrs.get(&attr)).copied()
    })
}

#[cfg(test)]
fn set_face_override(face_name: &str, attr: LFaceAttr, value: Value, defaults_frame: bool) {
    set_face_override_id(face_symbol_id(face_name), attr, value, defaults_frame);
}

fn set_face_override_id(face: SymId, attr: LFaceAttr, value: Value, defaults_frame: bool) {
    FACE_ATTR_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        let map = if defaults_frame {
            &mut state.defaults_overrides
        } else {
            &mut state.selected_overrides
        };
        map.entry(face).or_default().insert(attr, value);
    });
}

#[cfg(test)]
fn clear_face_overrides(face_name: &str, defaults_frame: bool) {
    clear_face_overrides_id(face_symbol_id(face_name), defaults_frame);
}

fn clear_face_overrides_id(face: SymId, defaults_frame: bool) {
    FACE_ATTR_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        if defaults_frame {
            state.defaults_overrides.remove(&face);
        } else {
            state.selected_overrides.remove(&face);
        }
    });
}

#[doc(hidden)]
pub fn clear_created_lisp_face(name: &str) {
    let face = face_symbol_id(name);
    FACE_ATTR_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        state.created_lisp_faces.remove(&face);
        state.selected_created.remove(&face);
        state.defaults_overrides.remove(&face);
        state.selected_overrides.remove(&face);
    });
}

fn merge_defaults_overrides_into_selected_id(face: SymId, mode: neovm_value::tagged::SymbolMode) {
    FACE_ATTR_STATE.with(|slot| {
        let mut state = slot.borrow_mut();
        let defaults = state.defaults_overrides.get(&face).cloned();
        if let Some(attrs) = defaults {
            let selected = state.selected_overrides.entry(face).or_default();
            for (attr, value) in attrs {
                // `unspecified` is `UNSPECIFIEDP` (`EQ` to the boot-time seed).
                // There is no `Qrelative` in xfaces.c; the relative skip stays
                // a name check. The caller passes its dynamic
                // `symbols-with-pos-enabled` binding.
                if face_value_is_sentinel(value, FaceSentinel::Unspecified, mode)
                    || value.is_bare_symbol_named("relative")
                {
                    continue;
                }
                selected.insert(attr, value);
            }
        }
    });
}

fn symbol_name_for_face_value(face: &Value) -> Option<String> {
    match face.kind() {
        ValueKind::Nil => Some("nil".to_string()),
        ValueKind::T => Some("t".to_string()),
        ValueKind::Symbol(id) => Some(resolve_sym(id).to_owned()),
        _ => None,
    }
}

fn require_symbol_face_name(face: &Value) -> Result<String, Flow> {
    symbol_name_for_face_value(face).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *face],
        )
    })
}

/// An interned face name after following every `face-alias` edge.
///
/// Keeping this distinct from an arbitrary Lisp `Value` prevents face-table
/// callers from accidentally looking up an unresolved alias.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResolvedFaceName(SymId);

impl ResolvedFaceName {
    fn from_symbol(value: Value, mode: neovm_value::tagged::SymbolMode) -> Option<Self> {
        value.as_symbol_id(mode).map(Self)
    }

    pub(crate) fn id(self) -> SymId {
        self.0
    }

    pub(crate) fn symbol(self) -> Value {
        Value::from_sym_id(self.0)
    }

    pub(crate) fn name(self) -> &'static str {
        resolve_sym(self.0)
    }

    pub(crate) fn is_canonical(self) -> bool {
        neovm_value::intern::is_canonical_id(self.0)
    }

    pub(crate) fn is_canonical_named(self, expected: &str) -> bool {
        self.is_canonical() && self.name() == expected
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResolvedFaceDesignator {
    Symbol(ResolvedFaceName),
    String(ResolvedFaceName),
    Other(Value),
}

impl ResolvedFaceDesignator {
    fn name(self) -> Option<ResolvedFaceName> {
        match self {
            Self::Symbol(name) | Self::String(name) => Some(name),
            Self::Other(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FaceDesignatorKind {
    Symbol,
    String,
}

impl FaceDesignatorKind {
    fn resolved(self, name: ResolvedFaceName) -> ResolvedFaceDesignator {
        match self {
            Self::Symbol => ResolvedFaceDesignator::Symbol(name),
            Self::String => ResolvedFaceDesignator::String(name),
        }
    }
}

/// GNU's `resolve_face_name` uses two different cycle contracts: predicates and
/// attribute access signal, while create-on-miss paths fall back to `default`.
/// Make callers choose instead of hiding that semantic difference in a bool.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FaceAliasCyclePolicy {
    Signal,
    UseDefault,
}

fn face_alias_target(
    eval: &neovm_eval::emacs_core::eval::Context,
    face: ResolvedFaceName,
) -> Option<ResolvedFaceName> {
    if face.symbol().is_nil() {
        return None;
    }
    // GNU reads the face symbol's own plist for `Qface_alias` (xfaces.c
    // resolve_face_name); resolving the designator's identity shares one
    // spelling set instead of re-interning both names per lookup.
    static FACE_ALIAS: WellKnown = WellKnown::FaceAlias;
    let target = eval.obarray().get_property_id(face.0, FACE_ALIAS.id())?;
    if target.is_nil() {
        return None;
    }
    ResolvedFaceName::from_symbol(target, eval.symbol_mode())
}

/// Follow `face-alias` properties exactly like GNU xfaces.c
/// `resolve_face_name`, including constant-space cycle detection.
fn resolve_face_designator(
    eval: &neovm_eval::emacs_core::eval::Context,
    face: Value,
    cycle_policy: FaceAliasCyclePolicy,
) -> Result<ResolvedFaceDesignator, Flow> {
    let symbol_mode = eval.symbol_mode();
    let (kind, origin) = match face.kind() {
        ValueKind::String => {
            let name = font_string_text(&face).expect("checked string");
            (
                FaceDesignatorKind::String,
                ResolvedFaceName(
                    Value::from_sym_id(intern((&name).as_ref()))
                        .as_symbol_id(symbol_mode)
                        .expect("interned face name must be a symbol"),
                ),
            )
        }
        _ => {
            let Some(name) = ResolvedFaceName::from_symbol(face, symbol_mode) else {
                return Ok(ResolvedFaceDesignator::Other(face));
            };
            (FaceDesignatorKind::Symbol, name)
        }
    };

    let mut tortoise = origin;
    let mut hare = origin;
    loop {
        let face_name = hare;
        let Some(first_hop) = face_alias_target(eval, hare) else {
            return Ok(kind.resolved(face_name));
        };

        let face_name = first_hop;
        let Some(second_hop) = face_alias_target(eval, first_hop) else {
            return Ok(kind.resolved(face_name));
        };

        hare = second_hop;
        tortoise = face_alias_target(eval, tortoise)
            .expect("hare cannot advance twice unless tortoise can advance once");
        if hare == tortoise {
            return match cycle_policy {
                FaceAliasCyclePolicy::Signal => {
                    Err(signal(LispCondition::CircularList, vec![origin.symbol()]))
                }
                FaceAliasCyclePolicy::UseDefault => Ok(kind.resolved(ResolvedFaceName(
                    Value::symbol("default")
                        .as_symbol_id(symbol_mode)
                        .expect("default must be an interned symbol"),
                ))),
            };
        }
    }
}

fn resolve_copy_source_face_symbol(
    eval: &neovm_eval::emacs_core::eval::Context,
    face: &Value,
    defaults_frame: bool,
) -> Result<ResolvedFaceName, Flow> {
    let _ = require_symbol_face_name(face)?;
    let resolved = resolve_face_designator(eval, *face, FaceAliasCyclePolicy::Signal)?
        .name()
        .expect("a required symbol resolves to a named face");
    if face_exists_for_domain(resolved, defaults_frame) {
        return Ok(resolved);
    }
    Err(invalid_face_error(*face))
}

fn resolve_face_name_for_domain(
    eval: &neovm_eval::emacs_core::eval::Context,
    face: &Value,
    defaults_frame: bool,
) -> Result<ResolvedFaceName, Flow> {
    match resolve_face_designator(eval, *face, FaceAliasCyclePolicy::Signal)? {
        ResolvedFaceDesignator::String(name) => {
            if face_exists_for_domain(name, defaults_frame) {
                Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("symbolp"), *face],
                ))
            } else {
                Err(invalid_face_error(Value::symbol(name.name())))
            }
        }
        ResolvedFaceDesignator::Symbol(name) => {
            if face_exists_for_domain(name, defaults_frame) {
                Ok(name)
            } else {
                Err(invalid_face_error(*face))
            }
        }
        ResolvedFaceDesignator::Other(_) => Err(invalid_face_error(*face)),
    }
}

fn resolve_face_name_for_merge(
    eval: &neovm_eval::emacs_core::eval::Context,
    face: &Value,
) -> Result<ResolvedFaceName, Flow> {
    match resolve_face_designator(eval, *face, FaceAliasCyclePolicy::Signal)? {
        ResolvedFaceDesignator::String(name) => {
            if face_exists_for_domain(name, true) {
                Ok(name)
            } else {
                Err(invalid_face_error(name.symbol()))
            }
        }
        ResolvedFaceDesignator::Symbol(name) => {
            if face_exists_for_domain(name, true) {
                Ok(name)
            } else {
                Err(invalid_face_error(*face))
            }
        }
        ResolvedFaceDesignator::Other(_) => Err(invalid_face_error(*face)),
    }
}

fn invalid_face_error(face: Value) -> Flow {
    neovm_value::error::signal_error_with_arg("Invalid face", face)
}

/// Face sentinels are `WellKnown` seeds, the same contract as GNU `DEFSYM`.
///
/// `WellKnown::id` is a compile-time index into the process-global registry.
/// It does not change when `unintern` drops the spelling or when a later
/// `intern` allocates a new symbol. `EpochSym` re-interned on a miss, so the
/// new symbol became `Qunspecified`. The seed prefix is mapped by position
/// across pdump restore (`intern/mod.rs` `SEED_SYMBOL_COUNT`), so these ids
/// are also stable across a dump load. A use site is one id compare: no
/// hash and no atomic.
#[inline]
const fn unspecified_id() -> SymId {
    WellKnown::Unspecified.id()
}

#[inline]
const fn ignore_defface_id() -> SymId {
    WellKnown::KeywordIgnoreDefface.id()
}

#[inline]
const fn reset_id() -> SymId {
    WellKnown::Reset.id()
}

#[inline]
const fn normal_id() -> SymId {
    WellKnown::Normal.id()
}

#[inline]
const fn line_id() -> SymId {
    WellKnown::Line.id()
}

#[inline]
const fn double_line_id() -> SymId {
    WellKnown::DoubleLine.id()
}

#[inline]
const fn wave_id() -> SymId {
    WellKnown::Wave.id()
}

#[inline]
const fn dots_id() -> SymId {
    WellKnown::Dots.id()
}

#[inline]
const fn dashes_id() -> SymId {
    WellKnown::Dashes.id()
}

#[inline]
const fn pressed_button_id() -> SymId {
    WellKnown::PressedButton.id()
}

#[inline]
const fn released_button_id() -> SymId {
    WellKnown::ReleasedButton.id()
}

#[inline]
const fn flat_button_id() -> SymId {
    WellKnown::FlatButton.id()
}

#[inline]
const fn bold_kw_id() -> SymId {
    WellKnown::KeywordBold.id()
}

#[inline]
const fn italic_kw_id() -> SymId {
    WellKnown::KeywordItalic.id()
}

#[inline]
const fn position_kw_id() -> SymId {
    WellKnown::KeywordPosition.id()
}

#[inline]
const fn color_kw_id() -> SymId {
    WellKnown::KeywordColor.id()
}

#[inline]
const fn style_kw_id() -> SymId {
    WellKnown::KeywordStyle.id()
}

#[inline]
const fn line_width_kw_id() -> SymId {
    WellKnown::KeywordLineWidth.id()
}

/// Pre-resolved `QCfamily` … `QCextend` ids. Index is `LFaceAttr` (starts at 1).
/// Slot 0 is unused. GNU dispatches these with `EQ` (`src/xfaces.c:4247-4286`).
const LFACE_KEYWORD_IDS: [SymId; 20] = [
    // Index 0 is not an `LFaceAttr`. Nil's seed id fills the slot so the
    // array stays a plain id table. `Family as u8 == 1` is asserted below.
    unsafe { SymId::from_raw(0) },
    WellKnown::KeywordFamily.id(),
    WellKnown::KeywordFoundry.id(),
    WellKnown::KeywordWidth.id(),
    WellKnown::KeywordHeight.id(),
    WellKnown::KeywordWeight.id(),
    WellKnown::KeywordSlant.id(),
    WellKnown::KeywordUnderline.id(),
    WellKnown::KeywordInverseVideo.id(),
    WellKnown::KeywordForeground.id(),
    WellKnown::KeywordBackground.id(),
    WellKnown::KeywordStipple.id(),
    WellKnown::KeywordOverline.id(),
    WellKnown::KeywordStrikeThrough.id(),
    WellKnown::KeywordBox.id(),
    WellKnown::KeywordFont.id(),
    WellKnown::KeywordInherit.id(),
    WellKnown::KeywordFontset.id(),
    WellKnown::KeywordDistantForeground.id(),
    WellKnown::KeywordExtend.id(),
];

const _: () = assert!(LFaceAttr::Family as u8 == 1);
const _: () = assert!(LFaceAttr::Extend as u8 == 19);

#[inline]
const fn lface_keyword_id(attr: LFaceAttr) -> SymId {
    LFACE_KEYWORD_IDS[attr as usize]
}

pub(crate) fn unspecified_face_symbol() -> Value {
    Value::from_sym_id(unspecified_id())
}

fn ignore_defface_symbol() -> Value {
    Value::from_sym_id(ignore_defface_id())
}

/// The three face sentinels. Each variant is one `WellKnown` seed, captured
/// when the symbol table is built. That is the same object GNU keeps in the
/// static `Qunspecified` / `QCignore_defface` / `Qreset` (`src/xfaces.c:296-304`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FaceSentinel {
    Unspecified,
    IgnoreDefface,
    Reset,
}

/// Classify by symbol identity. A later `intern` of the same spelling is
/// `None`: `unintern` does not change the seed, and the new symbol is not
/// `EQ` to it.
fn classify_face_sentinel(
    value: Value,
    mode: neovm_value::tagged::SymbolMode,
) -> Option<FaceSentinel> {
    if face_id_eq(value, unspecified_id(), mode) {
        Some(FaceSentinel::Unspecified)
    } else if face_id_eq(value, ignore_defface_id(), mode) {
        Some(FaceSentinel::IgnoreDefface)
    } else if face_id_eq(value, reset_id(), mode) {
        Some(FaceSentinel::Reset)
    } else {
        None
    }
}

fn face_value_is_sentinel(
    value: Value,
    sentinel: FaceSentinel,
    mode: neovm_value::tagged::SymbolMode,
) -> bool {
    classify_face_sentinel(value, mode) == Some(sentinel)
}

/// `UNSPECIFIEDP` or `IGNORE_DEFFACE_P`. `RESET_P` is not relative
/// (`src/xfaces.c:4206`, `4221`).
fn face_value_is_relative_sentinel(value: Value, mode: neovm_value::tagged::SymbolMode) -> bool {
    matches!(
        classify_face_sentinel(value, mode),
        Some(FaceSentinel::Unspecified | FaceSentinel::IgnoreDefface)
    )
}

/// GNU `EQ` (`src/lisp.h:1316-1324`): identical objects, and a symbol-with-pos
/// only when `symbols-with-pos-enabled` is on. The cycle check and the face
/// sentinel compares share this helper. An uninterned symbol never matches
/// the interned one. `face_inheritance_cycle` uses `EQ`
/// (`src/xfaces.c:2465-2466`, `2483-2484`).
#[inline]
fn same_object(a: Value, b: Value, mode: neovm_value::tagged::SymbolMode) -> bool {
    neovm_value::value::eq_value_swp(
        &a,
        &b,
        matches!(mode, neovm_value::tagged::SymbolMode::Positioned),
    )
}

/// `EQ` against a cached sentinel. `symbols-with-pos-enabled` is the caller's
/// dynamic binding (`Context::symbol_mode`), matching GNU `EQ`.
#[inline]
fn face_id_eq(value: Value, id: SymId, mode: neovm_value::tagged::SymbolMode) -> bool {
    same_object(value, Value::from_sym_id(id), mode)
}

/// Object identity with symbol-with-pos transparency off.
///
/// Used only where this function has no `Context`, so it cannot read the
/// dynamic `symbols-with-pos-enabled` binding. Realization
/// (`lisp_value_to_face_attr_resolved`, `runtime_unspecified_lisp_face_attr`)
/// is that site: the helper is also called from font code that has no
/// evaluator. The setter rewrites an `EQ`-matching `unspecified` to the
/// interned object before storing it. A style symbol inside a stored
/// underline or box plist is compared bare here for the same reason.
#[inline]
fn face_id_eq_bare(value: Value, id: SymId) -> bool {
    same_object(
        value,
        Value::from_sym_id(id),
        neovm_value::tagged::SymbolMode::Bare,
    )
}

/// GNU underline style symbols are `EQ` (`src/xfaces.c:3411-3416`, `6783-6792`).
fn eq_underline_style(
    value: Value,
    mode: neovm_value::tagged::SymbolMode,
) -> Option<UnderlineStyle> {
    if face_id_eq(value, line_id(), mode) {
        Some(UnderlineStyle::Line)
    } else if face_id_eq(value, double_line_id(), mode) {
        Some(UnderlineStyle::DoubleLine)
    } else if face_id_eq(value, wave_id(), mode) {
        Some(UnderlineStyle::Wave)
    } else if face_id_eq(value, dots_id(), mode) {
        Some(UnderlineStyle::Dots)
    } else if face_id_eq(value, dashes_id(), mode) {
        Some(UnderlineStyle::Dashes)
    } else {
        None
    }
}

/// GNU box style symbols are `EQ` (`src/xfaces.c:3512-3516`).
fn eq_box_style(value: Value, mode: neovm_value::tagged::SymbolMode) -> Option<BoxStyle> {
    if face_id_eq(value, pressed_button_id(), mode) {
        Some(BoxStyle::Pressed)
    } else if face_id_eq(value, released_button_id(), mode) {
        Some(BoxStyle::Raised)
    } else if face_id_eq(value, flat_button_id(), mode) {
        Some(BoxStyle::Flat)
    } else {
        None
    }
}

/// Attribute keyword dispatch is `EQ` against `QCfamily` and the rest
/// (`src/xfaces.c:4247-4286`), not a compare of the symbol's name.
fn lface_attr_eq(attr: Value, mode: neovm_value::tagged::SymbolMode) -> Option<LFaceAttr> {
    LFACE_ATTRS
        .iter()
        .copied()
        .find(|candidate| face_id_eq(attr, lface_keyword_id(*candidate), mode))
}

fn set_face_attr_eq(attr: Value, mode: neovm_value::tagged::SymbolMode) -> Option<SetFaceAttr> {
    if let Some(attr) = lface_attr_eq(attr, mode) {
        return Some(SetFaceAttr::LFace(attr));
    }
    if face_id_eq(attr, bold_kw_id(), mode) {
        return Some(SetFaceAttr::Alias(SetFaceAttrAlias::Bold));
    }
    if face_id_eq(attr, italic_kw_id(), mode) {
        return Some(SetFaceAttr::Alias(SetFaceAttrAlias::Italic));
    }
    None
}

/// Present a stored lface slot the way `internal-get-lisp-face-attribute` does.
///
/// `:ignore-defface` stays in the defaults vector. `Finternal_set_lisp_face_attribute`
/// writes it only when FRAME is t and the caller passed `unspecified`
/// (`src/xfaces.c:3256-3263`). `Finternal_copy_lisp_face` copies that slot
/// unchanged (`src/xfaces.c:3183`). The getter is what turns the sentinel
/// back into `unspecified` (`src/xfaces.c:4288-4289`). Merge still sees the
/// stored sentinel (`src/xfaces.c:4340-4343`). `reset` is not rewritten.
fn present_stored_lisp_face_attribute(
    value: Value,
    mode: neovm_value::tagged::SymbolMode,
) -> Value {
    // GNU xfaces.c:4288 `IGNORE_DEFFACE_P` is `EQ`, not the symbol name.
    // An uninterned symbol named `:ignore-defface` is returned unchanged.
    if face_value_is_sentinel(value, FaceSentinel::IgnoreDefface, mode) {
        unspecified_face_symbol()
    } else {
        value
    }
}

/// The leading `face' tag symbol stored in slot 0 of a Lisp face vector.
fn face_tag_symbol() -> Value {
    static ID: OnceLock<SymId> = OnceLock::new();
    Value::from_sym_id(*ID.get_or_init(|| intern("face")))
}

pub(crate) fn make_lisp_face_vector() -> Value {
    let unspecified = unspecified_face_symbol();
    let mut values = Vec::with_capacity(LISP_FACE_VECTOR_LEN);
    values.push(face_tag_symbol());
    values.extend((1..LISP_FACE_VECTOR_LEN).map(|_| unspecified));
    Value::vector(values)
}

fn reset_lisp_face_vector(vector: Value) {
    let unspecified = unspecified_face_symbol();
    let needs_replace = vector
        .as_vector_data()
        .is_some_and(|slots| slots.len() != LISP_FACE_VECTOR_LEN);
    if needs_replace {
        let mut values = vec![unspecified; LISP_FACE_VECTOR_LEN];
        values[0] = face_tag_symbol();
        let _ = vector.replace_vector_data(values);
        return;
    }
    let _ = vector.with_vector_data_mut(|slots| {
        // The bulk seam retired any captured backing before this exclusive
        // view; no marker can read these plain temporary owner words.
        slots[0] = face_tag_symbol();
        for slot in slots.iter_mut().take(LISP_FACE_VECTOR_LEN).skip(1) {
            *slot = unspecified;
        }
    });
}

fn copy_lisp_face_vector_slots(from: Value, to: Value) {
    let Some(source) = from.as_vector_data() else {
        return;
    };
    let _ = to.replace_vector_data(source.clone());
}

pub(crate) fn lisp_face_vector_attr(vector: Value, attr: LFaceAttr) -> Option<Value> {
    vector
        .as_vector_data()
        .and_then(|slots| slots.get(attr as usize))
}

pub(crate) fn set_lisp_face_vector_attr(vector: Value, attr: LFaceAttr, value: Value) {
    let _ = vector.set_vector_slot(attr as usize, value);
}

/// Mirrors GNU `font_clear_prop` (`src/font.c:3116-3164`, invoked from
/// `Finternal_set_lisp_face_attribute` at `src/xfaces.c:3754-3763`).
///
/// When a font-related face attribute (`:family`, `:foundry`, `:height`,
/// `:weight`, `:slant`, `:width`) is set while `vector[LFaceAttr::Font]` holds
/// a font, clone it into a `font-spec` with the overridden property (and any
/// dependent properties) cleared so the stored font no longer masks the edit
/// and subsequent `(set-face-font ...)` calls see a changed `:font` slot.
fn clear_lisp_face_font_prop(vector: Value, attr: LFaceAttr) -> Option<Value> {
    let primary_prop = match attr {
        LFaceAttr::Family => "family",
        LFaceAttr::Foundry => "foundry",
        LFaceAttr::Height => "size",
        LFaceAttr::Weight => "weight",
        LFaceAttr::Slant => "slant",
        LFaceAttr::Width => "width",
        _ => return None,
    };
    let font = lisp_face_vector_attr(vector, LFaceAttr::Font)?;
    if !is_font(&font) {
        return None;
    }
    let fields = font_value_fields(&font)?;
    let always_clear = matches!(
        attr,
        LFaceAttr::Family | LFaceAttr::Foundry | LFaceAttr::Width | LFaceAttr::Height
    );
    let has_primary = font_vector_get_flexible(fields, primary_prop).is_some_and(|v| !v.is_nil())
        || (attr == LFaceAttr::Height
            && font_vector_get_flexible(fields, "height").is_some_and(|v| !v.is_nil()));
    if !always_clear && !has_primary {
        return None;
    }

    let mut out = Vec::with_capacity(fields.len());
    out.push(Value::keyword(FONT_SPEC_TAG));
    let mut i = 1;
    while i + 1 < fields.len() {
        let key = fields.at(i);
        let val = fields.at(i + 1);
        let key_norm = key.as_bare_symbol_name().map(|s| s.trim_start_matches(':'));
        let drop_prop = match key_norm {
            // GNU `copy_font_spec` drops font-object-only slots and clears `:name`.
            Some("name" | "full-name" | "file") => true,
            Some(prop) => match attr {
                LFaceAttr::Family => matches!(
                    prop,
                    "family"
                        | "foundry"
                        | "width"
                        | "adstyle"
                        | "registry"
                        | "size"
                        | "height"
                        | "dpi"
                        | "spacing"
                        | "avgwidth"
                ),
                LFaceAttr::Foundry => matches!(
                    prop,
                    "foundry"
                        | "adstyle"
                        | "registry"
                        | "size"
                        | "height"
                        | "dpi"
                        | "spacing"
                        | "avgwidth"
                ),
                LFaceAttr::Height => {
                    matches!(prop, "size" | "height" | "dpi" | "spacing" | "avgwidth")
                }
                LFaceAttr::Weight => prop == "weight",
                LFaceAttr::Slant => prop == "slant",
                LFaceAttr::Width => matches!(prop, "width" | "avgwidth"),
                _ => false,
            },
            None => false,
        };
        if !drop_prop {
            out.push(key);
            out.push(val);
        }
        i += 2;
    }
    let cleared = Value::vector(out);
    set_lisp_face_vector_attr(vector, LFaceAttr::Font, cleared);
    Some(cleared)
}

fn set_lisp_face_vector_attr_with_font_derivatives(
    face_name: &str,
    vector: Value,
    attr: LFaceAttr,
    attr_value: Value,
    font_derivation_value: Value,
    mode: neovm_value::tagged::SymbolMode,
) -> Result<(bool, Option<Value>), Flow> {
    let mut changed = lisp_face_vector_attr(vector, attr) != Some(attr_value);
    set_lisp_face_vector_attr(vector, attr, attr_value);
    let mut cleared_font = None;
    if attr == LFaceAttr::Font && !is_reset_like_face_attr_value(&attr_value, mode) {
        for (derived_attr, derived_value) in
            derived_face_attrs_from_font_value(&font_derivation_value)
        {
            let (canonical_attr, canonical_value) = normalize_face_attr_for_set(
                face_name,
                SetFaceAttr::LFace(derived_attr),
                derived_value,
            )?;
            if lisp_face_vector_attr(vector, canonical_attr) != Some(canonical_value) {
                changed = true;
            }
            set_lisp_face_vector_attr(vector, canonical_attr, canonical_value);
        }
    } else if let Some(cleared) = clear_lisp_face_font_prop(vector, attr) {
        // GNU `Finternal_set_lisp_face_attribute` (`src/xfaces.c:3754-3793`):
        // `font_clear_prop` runs whenever a font-related attribute is set,
        // while `f->face_change` and `set_font_frame_param` remain gated on
        // `NILP (Fequal (old_value, value))` so no-op resets like
        // `(set-face-attribute 'default f :width 'normal ...)` inside
        // `set-frame-font` do not spuriously re-open the frame font.
        cleared_font = Some(cleared);
    }
    Ok((changed, cleared_font))
}

fn sync_face_overrides_from_lisp_face_vector(
    face_name: &str,
    vector: Value,
    defaults_frame: bool,
    mode: neovm_value::tagged::SymbolMode,
) {
    sync_face_overrides_from_lisp_face_vector_id(
        face_symbol_id(face_name),
        vector,
        defaults_frame,
        mode,
    );
}

fn sync_face_overrides_from_lisp_face_vector_id(
    face_id: SymId,
    vector: Value,
    defaults_frame: bool,
    mode: neovm_value::tagged::SymbolMode,
) {
    clear_face_overrides_id(face_id, defaults_frame);
    let Some(slots) = vector.as_vector_data() else {
        return;
    };
    for attr in LFACE_ATTRS {
        let value = slots
            .get(attr as usize)
            .unwrap_or_else(unspecified_face_symbol);
        if !face_value_is_sentinel(value, FaceSentinel::Unspecified, mode) {
            set_face_override_id(face_id, attr, value, defaults_frame);
        }
    }
}

fn make_lisp_face_vector_for_domain(face_name: &str, defaults_frame: bool) -> Value {
    make_lisp_face_vector_for_resolved(ResolvedFaceName(intern(face_name)), defaults_frame)
}

fn make_lisp_face_vector_for_resolved(face: ResolvedFaceName, defaults_frame: bool) -> Value {
    let mut values = Vec::with_capacity(LISP_FACE_VECTOR_LEN);
    values.push(Value::symbol("face"));
    values.extend(
        LFACE_ATTRS
            .iter()
            .map(|attr| lisp_face_attribute_value_for_resolved(face, *attr, defaults_frame)),
    );
    Value::vector(values)
}

pub(crate) fn make_lisp_face_vector_for_frame(face_name: &str) -> Value {
    make_lisp_face_vector_for_domain(face_name, false)
}

fn face_hash_entry_lisp_vector(entry: Value) -> Option<Value> {
    if entry.is_vector() {
        Some(entry)
    } else if entry.is_cons() {
        let vector = entry.cons_cdr();
        vector.is_vector().then_some(vector)
    } else {
        None
    }
}

fn runtime_unspecified_lisp_face_attr(attr: LFaceAttr, value: Value) -> bool {
    // The three symbols are `UNSPECIFIEDP` / `IGNORE_DEFFACE_P` / `RESET_P`.
    // `unspecified-fg` and `unspecified-bg` are color-name strings
    // (`src/xfaces.c` `map_tty_color`), not those EQ macros.
    // Realization (`runtime_face_from_lisp_face_vector`) has no Context.
    // `symbols-with-pos-enabled` is a dynamic binding, not a process global,
    // so this compare stays bare. The setter stores the interned sentinel.
    is_reset_like_face_attr_value(&value, neovm_value::tagged::SymbolMode::Bare)
        || (attr == LFaceAttr::Foreground && value.as_utf8_str() == Some("unspecified-fg"))
        || (attr == LFaceAttr::Background && value.as_utf8_str() == Some("unspecified-bg"))
}

fn frame_lisp_face_table_entries(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
) -> Vec<(SymId, Option<crate::face::LispFaceId>, Value)> {
    let Some(table) = eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| frame.face_hash_table())
    else {
        return Vec::new();
    };
    let Some(hash_table) = table.as_hash_table() else {
        return Vec::new();
    };

    hash_table
        .data
        .iter()
        .filter_map(|(key, entry)| match key.kind() {
            ValueKind::Symbol(symbol) => face_hash_entry_lisp_vector(*entry).map(|vector| {
                let lisp_face_id = entry
                    .is_cons()
                    .then(|| entry.cons_car().as_fixnum())
                    .flatten()
                    .or_else(|| {
                        eval.obarray()
                            .get_property_id(symbol, intern("face"))
                            .and_then(|value| value.as_fixnum())
                    })
                    .and_then(crate::face::LispFaceId::new);
                (symbol, lisp_face_id, vector)
            }),
            _ => None,
        })
        .collect()
}

fn frame_parameter_color_or_tty_default(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    param: FrameParam,
    tty_default: &str,
) -> Value {
    eval.frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.known_parameter(param))
        .filter(|value| value.is_string())
        .unwrap_or_else(|| Value::string(tty_default))
}

fn derived_font_attr_bit(attr: LFaceAttr) -> Option<u32> {
    match attr {
        LFaceAttr::Family
        | LFaceAttr::Foundry
        | LFaceAttr::Width
        | LFaceAttr::Height
        | LFaceAttr::Weight
        | LFaceAttr::Slant => Some(1_u32 << (attr as u8)),
        _ => None,
    }
}

pub(crate) fn frame_has_explicit_default_font_attr(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    attr: LFaceAttr,
) -> bool {
    let Some(bit) = derived_font_attr_bit(attr) else {
        return false;
    };
    eval.frame_manager()
        .get(frame_id)
        .is_some_and(|frame| frame.explicit_default_font_attrs & bit != 0)
}

fn note_explicit_default_font_attr(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    attr: LFaceAttr,
    value: Value,
) {
    let Some(bit) = derived_font_attr_bit(attr) else {
        return;
    };
    let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) else {
        return;
    };
    if runtime_unspecified_lisp_face_attr(attr, value) {
        frame.explicit_default_font_attrs &= !bit;
    } else {
        frame.explicit_default_font_attrs |= bit;
    }
}

fn sync_explicit_default_font_attrs_from_vector(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    vector: Value,
) {
    for attr in [
        LFaceAttr::Family,
        LFaceAttr::Foundry,
        LFaceAttr::Width,
        LFaceAttr::Height,
        LFaceAttr::Weight,
        LFaceAttr::Slant,
    ] {
        let value = lisp_face_vector_attr(vector, attr).unwrap_or_else(unspecified_face_symbol);
        note_explicit_default_font_attr(eval, frame_id, attr, value);
    }
}

pub(crate) fn realize_default_lisp_face_for_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
) {
    let Some(vector) =
        ensure_frame_lisp_face_vector(eval, frame_id, "default", FrameFaceInitial::SelectedBase)
    else {
        return;
    };
    let (window_system, default_face_done) = {
        let Some(frame) = eval.frame_manager().get(frame_id) else {
            return;
        };
        // GNU `realize_default_face` drives `set_lface_from_font` with
        // `f->default_face_done_p` as FORCE_P (src/xfaces.c:6029).  The first
        // realization fills only unspecified slots; later realizations replace
        // every font-derived slot with the opened frame font's value.
        (frame.effective_window_system(), frame.default_face_done)
    };

    if window_system.is_none() {
        set_lisp_face_vector_attr(vector, LFaceAttr::Family, Value::string("default"));
        set_lisp_face_vector_attr(vector, LFaceAttr::Foundry, Value::string("default"));
        set_lisp_face_vector_attr(vector, LFaceAttr::Width, Value::symbol("normal"));
        set_lisp_face_vector_attr(vector, LFaceAttr::Height, Value::fixnum(1));
        if lisp_face_vector_attr(vector, LFaceAttr::Weight)
            .is_none_or(|value| runtime_unspecified_lisp_face_attr(LFaceAttr::Weight, value))
        {
            set_lisp_face_vector_attr(vector, LFaceAttr::Weight, Value::symbol("normal"));
        }
        if lisp_face_vector_attr(vector, LFaceAttr::Slant)
            .is_none_or(|value| runtime_unspecified_lisp_face_attr(LFaceAttr::Slant, value))
        {
            set_lisp_face_vector_attr(vector, LFaceAttr::Slant, Value::symbol("normal"));
        }
        if lisp_face_vector_attr(vector, LFaceAttr::Fontset)
            .is_none_or(|value| runtime_unspecified_lisp_face_attr(LFaceAttr::Fontset, value))
        {
            set_lisp_face_vector_attr(vector, LFaceAttr::Fontset, Value::NIL);
        }
    } else {
        for attr in [
            LFaceAttr::Family,
            LFaceAttr::Foundry,
            LFaceAttr::Width,
            LFaceAttr::Height,
            LFaceAttr::Weight,
            LFaceAttr::Slant,
        ] {
            if !default_face_done && frame_has_explicit_default_font_attr(eval, frame_id, attr) {
                continue;
            }
            let fallback = live_frame_font_attribute_fallback(eval, frame_id, attr);
            if let Some(value) = fallback {
                set_lisp_face_vector_attr(vector, attr, value);
            }
        }
        // `set_lface_from_font` sets the `font` slot regardless of FORCE_P
        // ("The exception is `font' attribute").
        if let Some(font) = live_frame_font_attribute_fallback(eval, frame_id, LFaceAttr::Font) {
            set_lisp_face_vector_attr(vector, LFaceAttr::Font, font);
        }
        // GNU `realize_default_face` (`src/xfaces.c:6030`) unconditionally
        // writes `fontset_name (FRAME_FONTSET (f))` into the `default` face's
        // `:fontset` slot on every GUI realization, overwriting any prior user
        // override. `x_new_font` fills `FRAME_FONTSET` from `fontset_from_font`
        // when the font object is opened. `faces.el` later stores the user's
        // font request (often nil) in `font-parameter`; that request is not
        // `FRAME_FONT`, so a realization after the clear still reads the frame
        // fontset. Until an opened font exists, or the script table is not
        // loaded, the canonical default fontset name stays in the slot and the
        // next realization retries.
        let fontset_name = super::fontset::ensure_frame_fontset(eval, frame_id)
            .unwrap_or_else(|| super::fontset::DEFAULT_FONTSET_NAME.to_string());
        set_lisp_face_vector_attr(vector, LFaceAttr::Fontset, Value::string(fontset_name));
        if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
            frame.default_face_done = true;
        }
    }

    for attr in [
        LFaceAttr::Extend,
        LFaceAttr::Underline,
        LFaceAttr::Overline,
        LFaceAttr::StrikeThrough,
        LFaceAttr::Box,
        LFaceAttr::InverseVideo,
        LFaceAttr::Stipple,
    ] {
        if lisp_face_vector_attr(vector, attr)
            .is_none_or(|value| runtime_unspecified_lisp_face_attr(attr, value))
        {
            set_lisp_face_vector_attr(vector, attr, Value::NIL);
        }
    }

    if lisp_face_vector_attr(vector, LFaceAttr::Foreground)
        .is_none_or(|value| runtime_unspecified_lisp_face_attr(LFaceAttr::Foreground, value))
    {
        let value = frame_parameter_color_or_tty_default(
            eval,
            frame_id,
            FrameParam::ForegroundColor,
            "unspecified-fg",
        );
        set_lisp_face_vector_attr(vector, LFaceAttr::Foreground, value);
    }
    if lisp_face_vector_attr(vector, LFaceAttr::Background)
        .is_none_or(|value| runtime_unspecified_lisp_face_attr(LFaceAttr::Background, value))
    {
        let value = frame_parameter_color_or_tty_default(
            eval,
            frame_id,
            FrameParam::BackgroundColor,
            "unspecified-bg",
        );
        set_lisp_face_vector_attr(vector, LFaceAttr::Background, value);
    }
}

/// Palette resolved through the frame terminal's Lisp tty color table,
/// keyed by the color string exactly as it appears in the lface vector.
pub(crate) type TtyColorMap = rustc_hash::FxHashMap<String, crate::face::Color>;

/// The color-realization policy for converting lface color SPECS into
/// renderable colors -- the type-level analogue of GNU's realize step,
/// where the same lface vector realizes differently per frame class
/// (`realize_gui_face` loads X colors, `realize_tty_face` routes names
/// through `map_tty_color`). Threading this instead of an optional map
/// gives every conversion site one `resolve` choke point and makes it
/// impossible to consult the palette without saying which policy is in
/// force.
static EMPTY_PLATFORM_COLORS: neomacs_display_protocol::PlatformColorMap =
    neomacs_display_protocol::PlatformColorMap::empty();

#[derive(Clone, Copy)]
pub(crate) enum FaceColorResolver<'a> {
    /// GUI frames and Lisp-query table builds: numeric spec -> platform logical
    /// colors -> X11 `rgb.txt`.
    Standard(&'a neomacs_display_protocol::PlatformColorMap),
    /// TTY frames: the terminal's registered palette wins, then the
    /// standard parse as GNU's failed-tty_lookup_color fallback.
    TtyPalette {
        tty: &'a TtyColorMap,
        platform: &'a neomacs_display_protocol::PlatformColorMap,
    },
    /// Win32 GUI frames (**UNATTESTED** against a Windows GNU Emacs 31.1
    /// binary; source contract `src/w32fns.c:852-879, 931-973` at
    /// `a360712c9d`): resolves live `w32-color-map` entries (plus numeric
    /// 8-bit truncation and trailing-digit stripping) without any overhead on
    /// non-Windows platforms.
    Win32Live(&'a neovm_eval::emacs_core::eval::Context),
}

impl<'a> FaceColorResolver<'a> {
    fn for_gui(eval: &'a neovm_eval::emacs_core::eval::Context) -> Self {
        if eval.platform_colors().is_win32() {
            Self::Win32Live(eval)
        } else {
            Self::Standard(eval.platform_colors())
        }
    }

    fn platform(self) -> &'a neomacs_display_protocol::PlatformColorMap {
        match self {
            Self::Standard(platform) | Self::TtyPalette { platform, .. } => platform,
            Self::Win32Live(eval) => eval.platform_colors(),
        }
    }

    /// Realize a color SPEC into render-layer pixels under this frame-class
    /// policy — the sole bridge from [`crate::face::SpecifiedColor`] to
    /// [`crate::face::RealizedColor`], mirroring GNU's realize_*_face step.
    fn realize(self, spec: &crate::face::SpecifiedColor) -> Option<crate::face::RealizedColor> {
        use crate::face::{Color, SpecifiedColor};
        match spec {
            SpecifiedColor::Named(s) => {
                let standard = || Color::parse_with_platform(s, self.platform());
                match self {
                    Self::Standard(_) => standard(),
                    Self::TtyPalette { tty, .. } => tty.get(s.as_str()).copied().or_else(standard),
                    Self::Win32Live(eval) => {
                        resolve_w32_color_16bit_live(eval, s).map(|(r, g, b)| {
                            Color::rgb((r >> 8) as u8, (g >> 8) as u8, (b >> 8) as u8)
                        })
                    }
                }
            }
            SpecifiedColor::Rgb(r, g, b) => Some(Color::rgb(*r, *g, *b)),
            // Frame-default substitution happens before this boundary
            // (realize_default_lisp_face_for_frame rewrites the default
            // face's vector), so these realize to no color and downstream
            // frame defaults apply.
            SpecifiedColor::Unspecified
            | SpecifiedColor::FrameForeground
            | SpecifiedColor::FrameBackground => None,
        }
    }
}

/// GNU `tty_lookup_color` (xfaces.c:1083): resolve one color string through
/// the Lisp `tty-color-desc`, which canonicalizes the name, prefers the
/// palette registered by `xterm-register-default-colors`, and otherwise
/// approximates. Returns None when the machinery is not loaded or cannot
/// resolve the name -- callers then keep the context-free parse, mirroring
/// GNU's "not resolved" fallback rather than signalling.
///
/// `tty-color-desc` answers `(NAME INDEX R G B)` and GNU keeps the INDEX:
/// `tty_lookup_color` stores it as `tty_color->pixel` (xfaces.c:1102) and
/// `map_tty_color` puts it straight into the realized face's colour slot
/// (xfaces.c:6640-6648).  Keep it here for the same reason -- it is the number
/// the terminal writer must emit, and nothing downstream of Lisp can re-derive
/// it, because the palette it was searched in is `tty-color-alist`, per-terminal
/// Lisp data that `tty-color-define` can change.  The RGB is kept alongside for
/// the consumers that must show a colour rather than write one (snapshots,
/// `:distant-foreground` distance, the layout bridge's pixel).
fn tty_color_desc_rgb(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    name: &str,
    color_cells: i64,
) -> Option<crate::face::Color> {
    if !eval.obarray().fboundp("tty-color-desc") {
        return None;
    }
    let desc = eval
        .funcall_general(Value::symbol("tty-color-desc"), vec![Value::string(name)])
        .ok()?;
    let items = list_to_vec(&desc)?;
    if items.len() < 5 {
        return None;
    }
    let (r, g, b) = (
        items[2].as_fixnum()?,
        items[3].as_fixnum()?,
        items[4].as_fixnum()?,
    );
    // tty-color-alist stores 16-bit components (xterm-rgb-convert-to-16bit).
    let to8 = |v: i64| (v.clamp(0, 65535) / 257) as u8;
    let rgb = crate::face::Color::rgb(to8(r), to8(g), to8(b));
    // GNU checks the INDEX is a number and gives up on the whole descriptor
    // otherwise (`if (! FIXNUMP (XCAR (XCDR (color_desc)))) return false;`,
    // xfaces.c:1098-1099).
    let index = items[1].as_fixnum()?;
    Some(
        match TerminalColor::from_tty_color_desc(index, color_cells) {
            Some(terminal) => rgb.with_terminal(terminal),
            None => return None,
        },
    )
}

/// Collect every foreground/background/distant-foreground color string in the
/// frame's face vectors and resolve each through `tty-color-desc`, exactly as
/// GNU `map_tty_color` does per attribute during `realize_tty_face`. One
/// funcall per unique name per sync -- face sync runs on face changes, not per
/// redisplay frame.
fn build_tty_color_map(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
) -> TtyColorMap {
    let symbol_mode = eval.symbol_mode();
    let mut names: Vec<String> = Vec::new();
    for (_face_name, _lisp_face_id, vector) in frame_lisp_face_table_entries(eval, frame_id) {
        let note = |s: Option<&str>, names: &mut Vec<String>| {
            if let Some(s) = s
                && !s.is_empty()
                && s != "unspecified-fg"
                && s != "unspecified-bg"
                && !names.iter().any(|n| n == s)
            {
                names.push(s.to_owned());
            }
        };
        for attr in [
            LFaceAttr::Foreground,
            LFaceAttr::Background,
            LFaceAttr::DistantForeground,
        ] {
            let Some(value) = lisp_face_vector_attr(vector, attr) else {
                continue;
            };
            let s = match value.kind() {
                ValueKind::Cons => value.cons_car().as_utf8_str(),
                _ => value.as_utf8_str(),
            };
            note(s, &mut names);
        }
        // GNU map_tty_color also resolves LFACE_UNDERLINE_INDEX: an
        // underline spec carries a color as a bare string or a plist
        // :color entry.
        if let Some(value) = lisp_face_vector_attr(vector, LFaceAttr::Underline) {
            note(value.as_utf8_str(), &mut names);
            if let Some(plist) = list_to_vec(&value) {
                let mut i = 0;
                while i + 1 < plist.len() {
                    if face_id_eq(plist[i], color_kw_id(), symbol_mode) {
                        note(
                            plist[i + 1]
                                .as_utf8_str()
                                .or_else(|| plist[i + 1].as_symbol_name(symbol_mode)),
                            &mut names,
                        );
                    }
                    i += 2;
                }
            }
        }
    }
    // `tty-color-24bit` keys on `(display-color-cells)` (tty-colors.el:834), so
    // the same number decides whether the INDEX `tty-color-desc` returns is a
    // palette subscript or a packed 24-bit pixel. Read it once per sync, not
    // once per colour.
    let color_cells = crate::emacs_core::terminal::pure::terminal_runtime_color_cells();
    let mut map = TtyColorMap::default();
    for name in names {
        if let Some(color) = tty_color_desc_rgb(eval, &name, color_cells) {
            map.insert(name, color);
        }
    }
    map
}

/// Read `tty-color-alist` -- the terminal's registered palette
/// (lisp/term/tty-colors.el:773-786) -- into the data form the layout engine
/// searches.
///
/// GNU never reads it this way: every C caller goes through `tty-color-desc`.
/// This snapshot exists only for the one realization path that has no evaluator
/// to call it with, and it is the SAME list, so `tty-color-define` moves both.
fn snapshot_tty_color_alist(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> neomacs_display_protocol::TtyPalette {
    use neomacs_display_protocol::{TtyPalette, TtyPaletteEntry};
    if !eval.obarray().fboundp("tty-color-alist") {
        return TtyPalette::default();
    }
    let Ok(alist) = eval.funcall_general(Value::symbol("tty-color-alist"), Vec::new()) else {
        return TtyPalette::default();
    };
    let Some(rows) = list_to_vec(&alist) else {
        return TtyPalette::default();
    };
    // tty-color-alist stores 16-bit components (xterm-rgb-convert-to-16bit),
    // and `tty-color-approximate` compares them shifted down by 8.
    let to8 = |v: i64| (v.clamp(0, 65535) / 257) as u8;
    let entries = rows
        .iter()
        .filter_map(|row| {
            let items = list_to_vec(row)?;
            if items.len() < 2 {
                return None;
            }
            let name = items[0].as_utf8_str()?.to_owned();
            let index = items[1].as_fixnum()?;
            // A row registered without RGB is never a candidate for
            // approximating another colour (lisp/term/tty-colors.el:895-896),
            // but it is still reachable by name.
            let component = |at: usize| items.get(at).and_then(|value| value.as_fixnum());
            let rgb = match (component(2), component(3), component(4)) {
                (Some(r), Some(g), Some(b)) => Some((to8(r), to8(g), to8(b))),
                _ => None,
            };
            Some(TtyPaletteEntry { name, index, rgb })
        })
        .collect();
    TtyPalette::new(
        entries,
        crate::emacs_core::terminal::pure::terminal_runtime_color_cells(),
    )
}

pub(crate) fn runtime_face_from_lisp_face_vector(face_name: &str, vector: Value) -> RuntimeFace {
    runtime_face_from_lisp_face_vector_resolved(
        face_name,
        vector,
        FaceColorResolver::Standard(&EMPTY_PLATFORM_COLORS),
    )
}

pub(crate) fn runtime_face_from_lisp_face_vector_resolved(
    face_name: &str,
    vector: Value,
    resolver: FaceColorResolver<'_>,
) -> RuntimeFace {
    let mut face = RuntimeFace::new(face_name);
    for attr in LFACE_ATTRS {
        let Some(value) = lisp_face_vector_attr(vector, attr) else {
            continue;
        };
        let terminal_default = crate::face::realization::enabled()
            && matches!(attr, LFaceAttr::Foreground | LFaceAttr::Background)
            && matches!(
                value.as_utf8_str(),
                Some("unspecified-fg" | "unspecified-bg")
            );
        // GNU `merge_face_vectors` copies `reset` (which is `!UNSPECIFIEDP`)
        // over inherited `:fontset` values so `face_fontset` sees `!STRINGP`
        // and falls back to the frame's default fontset.
        let fontset_reset = attr == LFaceAttr::Fontset
            && face_value_is_sentinel(
                value,
                FaceSentinel::Reset,
                neovm_value::tagged::SymbolMode::Bare,
            );
        if !terminal_default && !fontset_reset && runtime_unspecified_lisp_face_attr(attr, value) {
            continue;
        }
        if let Some(face_attr) = lisp_value_to_face_attr_resolved(attr, value, resolver) {
            face.set_attribute(attr, face_attr);
            if attr == LFaceAttr::Underline {
                face.color_specifications.underline_operations =
                    crate::face::underline_color_operations(&value);
            }
        }
    }
    face
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FRAME_LISP_FACE_TABLE_REBUILDS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

/// Count entries to the full Lisp-face-table walk. Redisplay's cache hit
/// does not come through here; `internal-char-font` on the parent does, once
/// per call.
#[cfg(any(test, feature = "test-support"))]
fn note_frame_lisp_face_table_rebuild() {
    FRAME_LISP_FACE_TABLE_REBUILDS.with(|count| {
        count.set(count.get().saturating_add(1));
    });
}

#[cfg(not(any(test, feature = "test-support")))]
#[inline(always)]
fn note_frame_lisp_face_table_rebuild() {}

#[cfg(any(test, feature = "test-support"))]
#[cfg(test)]
pub(crate) fn reset_frame_lisp_face_table_rebuilds() {
    FRAME_LISP_FACE_TABLE_REBUILDS.with(|count| count.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg(test)]
pub(crate) fn frame_lisp_face_table_rebuilds() -> u64 {
    FRAME_LISP_FACE_TABLE_REBUILDS.with(|count| count.get())
}

/// Materialize a frame's authoritative Lisp face specifications into an
/// isolated runtime table.  This is a derived value: callers may use it for a
/// Lisp query or install it as redisplay's cache, but must never mutate it as
/// face-definition state.
pub(crate) fn runtime_face_table_from_frame_lisp_faces(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    preserve_default_baseline: bool,
) -> crate::face::FaceTable {
    note_frame_lisp_face_table_rebuild();
    runtime_face_table_from_frame_lisp_faces_resolved(
        eval,
        frame_id,
        preserve_default_baseline,
        FaceColorResolver::for_gui(eval),
    )
}

pub(crate) fn runtime_face_table_from_frame_lisp_faces_resolved(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    preserve_default_baseline: bool,
    resolver: FaceColorResolver<'_>,
) -> crate::face::FaceTable {
    // Preserve the already-established default face baseline.  In particular,
    // Lisp `font-at` queries retain relative inline heights until actual font
    // realization; replacing the baseline with the frame's concrete default
    // height here would prematurely collapse that semantic distinction.
    let mut table = if preserve_default_baseline {
        eval.face_table().clone()
    } else {
        crate::face::FaceTable::new()
    };
    table.set_platform_colors(eval.platform_colors_arc());
    let default_sym = intern("default");
    for (symbol, lisp_face_id, vector) in frame_lisp_face_table_entries(eval, frame_id) {
        if preserve_default_baseline && symbol == default_sym {
            continue;
        }
        let face_name = resolve_sym(symbol);
        let runtime_face = runtime_face_from_lisp_face_vector_resolved(face_name, vector, resolver);
        let sym_val = Value::from_sym_id(symbol);
        if let Some(lisp_face_id) = lisp_face_id {
            table.define_lisp_face_symbol(lisp_face_id, sym_val, runtime_face);
        } else {
            table.define_symbol(sym_val, runtime_face);
        }
    }
    table
}

/// Refresh the runtime table by re-deriving only the names marked dirty,
/// reusing every untouched entry from `previous` through shared copy-on-write
/// storage. GNU never re-derives an unchanged definition: a set writes one
/// vector slot (xfaces.c:3767-3773) and definitions live on as the frame's
/// face vectors; realization is content-keyed (lookup_face, xfaces.c:5064).
///
/// `default` is always re-derived: `realize_default_lisp_face_for_frame`
/// refreshes its vector from live frame parameters right before a refresh,
/// outside any named change record.
pub(crate) fn runtime_face_table_from_frame_lisp_faces_incremental(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    previous: &crate::face::FaceTable,
    dirty: &rustc_hash::FxHashSet<Box<str>>,
) -> crate::face::FaceTable {
    let mut table = previous.clone();
    table.set_platform_colors(eval.platform_colors_arc());
    let Some(frame_table) = eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| frame.face_hash_table())
    else {
        return table;
    };
    let Some(hash_table) = frame_table.as_hash_table() else {
        return table;
    };
    for (key, entry) in &hash_table.data {
        let ValueKind::Symbol(symbol) = key.kind() else {
            continue;
        };
        let Some(vector) = face_hash_entry_lisp_vector(*entry) else {
            continue;
        };
        let face_name = resolve_sym(symbol);
        let sym_val = Value::from_sym_id(symbol);
        if symbol != intern("default")
            && !dirty.contains(face_name)
            && previous.faces.map.contains_key(&sym_val)
        {
            continue;
        }
        let lisp_face_id = entry
            .is_cons()
            .then(|| entry.cons_car().as_fixnum())
            .flatten()
            .or_else(|| {
                eval.obarray()
                    .get_property_id(symbol, intern("face"))
                    .and_then(|value| value.as_fixnum())
            })
            .and_then(crate::face::LispFaceId::new);
        let runtime_face = runtime_face_from_lisp_face_vector_resolved(
            face_name,
            vector,
            FaceColorResolver::for_gui(eval),
        );
        if let Some(lisp_face_id) = lisp_face_id {
            table.define_lisp_face_symbol(lisp_face_id, sym_val, runtime_face);
        } else {
            table.define_symbol(sym_val, runtime_face);
        }
    }
    table
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MergePointKind {
    Normal,
    Remap,
}

/// Active named-face / remapping recursion stack, mirroring GNU
/// `push_named_merge_point` (`src/xfaces.c:1976-2004`).
///
/// Stack-scoped (`push` on entry, `pop` on return) so diamond DAGs like
/// `((a b c) (b d) (c d) (d (:weight bold)))` resolve `d` on both branches,
/// while self-remapping `((x (:weight bold) x))` reaches unremapped `x` once
/// and breaks infinite `Remap -> Remap` or `Normal -> Normal` cycles.
struct MergeStack {
    frames: Vec<(Value, MergePointKind)>,
}

impl MergeStack {
    fn new() -> Self {
        Self { frames: Vec::new() }
    }

    fn push(
        &mut self,
        key: Value,
        kind: MergePointKind,
        mode: neovm_value::tagged::SymbolMode,
    ) -> bool {
        if self.frames.len() >= 64 {
            return false;
        }
        for &(prev_key, prev_kind) in self.frames.iter().rev() {
            if same_object(prev_key, key, mode) {
                if prev_kind == kind {
                    return false;
                } else if prev_kind == MergePointKind::Remap {
                    break;
                }
            }
        }
        self.frames.push((key, kind));
        true
    }

    fn pop(&mut self) {
        self.frames.pop();
    }
}

enum FrameFaceSource<'a> {
    Cached(&'a crate::face::FaceTable),
    Demand {
        frame_id: FrameId,
        preserve_default_baseline: bool,
        bootstrap: std::cell::OnceCell<crate::face::FaceTable>,
    },
}

/// Read-only per-face view of a live frame's Lisp face definitions.
///
/// Reuses the frame's warm `FrameFaceRealizationCache` when its generation is
/// current (`Cached`), and otherwise decodes only the faces touched by the
/// query directly from `frame->face_hash_table` (`Demand`). Both arms share
/// the exact same GNU `merge_face_ref` / `merge_named_face` resolution engine
/// so `Demand` and `Cached` produce identical resolved faces without ever
/// walking all faces in `frame->face_hash_table`.
pub(crate) struct FrameFaceView<'a> {
    eval: &'a neovm_eval::emacs_core::eval::Context,
    source: FrameFaceSource<'a>,
}

impl<'a> FrameFaceView<'a> {
    pub(crate) fn new(
        eval: &'a neovm_eval::emacs_core::eval::Context,
        frame_id: FrameId,
        preserve_default_baseline: bool,
    ) -> Self {
        let generation = eval.face_change_count();
        let source = match eval
            .frame_manager()
            .get(frame_id)
            .and_then(|frame| frame.face_realization.table(generation))
        {
            Some(table) => FrameFaceSource::Cached(table),
            None => FrameFaceSource::Demand {
                frame_id,
                preserve_default_baseline,
                bootstrap: std::cell::OnceCell::new(),
            },
        };
        Self { eval, source }
    }

    pub(crate) fn from_cached(
        eval: &'a neovm_eval::emacs_core::eval::Context,
        table: &'a crate::face::FaceTable,
    ) -> Self {
        Self {
            eval,
            source: FrameFaceSource::Cached(table),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_demand_for_test(
        eval: &'a neovm_eval::emacs_core::eval::Context,
        frame_id: FrameId,
        preserve_default_baseline: bool,
    ) -> Self {
        Self {
            eval,
            source: FrameFaceSource::Demand {
                frame_id,
                preserve_default_baseline,
                bootstrap: std::cell::OnceCell::new(),
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn is_cached(&self) -> bool {
        matches!(self.source, FrameFaceSource::Cached(_))
    }

    fn tty_palette(&self) -> Option<&neomacs_display_protocol::TtyPalette> {
        match &self.source {
            FrameFaceSource::Cached(table) => table.tty_palette(),
            FrameFaceSource::Demand { .. } => None,
        }
    }

    fn raw_face_by_key(&self, key: Value, name: &str) -> Option<RuntimeFace> {
        match &self.source {
            FrameFaceSource::Cached(table) => table.faces.map.get(&key).cloned(),
            FrameFaceSource::Demand {
                frame_id,
                preserve_default_baseline,
                bootstrap,
            } => {
                let default_key = Value::symbol(&WellKnown::Default);
                // Preserve the unseeded unit-test default baseline ONLY when
                // the frame has never been seeded, realized, or mutated (so
                // `frame->face_hash_table['default']` still holds only the
                // synthetic TTY placeholder `:height 1`). Once any live font
                // seed, redisplay, or face edit occurs, decode directly from
                // the frame's own `face_hash_table` (falling back only to
                // bootstrap `FaceTable::new()`), identically to `Cached` and
                // without leaking another frame's `eval.face_table()`.
                let unseeded_placeholder = *preserve_default_baseline
                    && self.eval.frame_manager().get(*frame_id).is_some_and(|f| {
                        !f.default_face_done
                            && f.face_realization.generation.is_none()
                            && f.face_realization.dirty_definitions.is_empty()
                            && !f.face_realization.definitions_all_dirty
                    });
                if unseeded_placeholder && key == default_key {
                    return self.eval.face_table().faces.map.get(&key).cloned();
                }
                if let Some(vector) =
                    lookup_frame_lisp_face_vector_by_symbol(self.eval, *frame_id, key)
                        .and_then(face_hash_entry_lisp_vector)
                {
                    return Some(runtime_face_from_lisp_face_vector_resolved(
                        name,
                        vector,
                        FaceColorResolver::for_gui(self.eval),
                    ));
                }
                if unseeded_placeholder {
                    self.eval.face_table().faces.map.get(&key).cloned()
                } else {
                    bootstrap
                        .get_or_init(crate::face::FaceTable::new)
                        .faces
                        .map
                        .get(&key)
                        .cloned()
                }
            }
        }
    }

    fn raw_default(&self) -> RuntimeFace {
        let default_key = Value::symbol(&WellKnown::Default);
        self.raw_face_by_key(default_key, "default")
            .unwrap_or_else(|| RuntimeFace::new("default"))
    }

    /// Resolve the `default` face with `remapping` applied.
    pub(crate) fn resolve_default(&self, remapping: &FaceRemapping) -> RuntimeFace {
        let mut target = self.raw_default();
        if !remapping.is_empty() {
            let default_key = Value::symbol(&WellKnown::Default);
            let mut stack = MergeStack::new();
            self.merge_named_face_value(
                default_key,
                "default",
                &mut target,
                remapping,
                &mut stack,
                0,
            );
        }
        target
    }

    /// Resolve a named face reference starting from the unremapped `default`
    /// face, matching GNU `lookup_named_face` (`src/xfaces.c:5145-5173`).
    pub(crate) fn resolve_named_with_remapping(
        &self,
        face_ref: Value,
        remapping: &FaceRemapping,
    ) -> RuntimeFace {
        let mut target = self.raw_default();
        let default_key = Value::symbol(&WellKnown::Default);
        if face_ref == default_key && remapping.is_empty() {
            return target;
        }
        let mut stack = MergeStack::new();
        self.merge_face_ref(face_ref, &mut target, remapping, &mut stack, 0);
        target
    }

    /// Resolve a sequence of Lisp `face` property values (text property then
    /// priority-sorted overlays) on top of the remapped `default` face,
    /// matching GNU `face_at_buffer_position` / `face_at_string_position`.
    pub(crate) fn resolve_face_values_with_remapping(
        &self,
        face_values: &[Value],
        remapping: &FaceRemapping,
    ) -> RuntimeFace {
        let mut target = self.resolve_default(remapping);
        let mut stack = MergeStack::new();
        for &face_val in face_values {
            self.merge_face_ref(face_val, &mut target, remapping, &mut stack, 0);
        }
        target
    }

    fn merge_named_face_value(
        &self,
        key: Value,
        name: &str,
        target: &mut RuntimeFace,
        remapping: &FaceRemapping,
        stack: &mut MergeStack,
        depth: usize,
    ) {
        if depth >= face_ref::MAX_FACE_REF_DEPTH {
            return;
        }
        let mode = self.eval.symbol_mode();
        let Some(mut normal_guard) =
            face_ref::MergePointGuard::enter(stack, key, MergePointKind::Normal, mode)
        else {
            return;
        };
        if let Some(remap_spec) = remapping.raw_spec_by_key(key)
            && let Some(mut remap_guard) = face_ref::MergePointGuard::enter(
                &mut normal_guard,
                key,
                MergePointKind::Remap,
                mode,
            )
        {
            self.merge_face_ref(remap_spec, target, remapping, &mut remap_guard, depth + 1);
            return;
        }
        if let Some(mut raw) = self.raw_face_by_key(key, name) {
            let inherit_ref = raw.inherit.take();
            if let Some(inherit_ref) = inherit_ref {
                self.merge_face_ref(inherit_ref, target, remapping, &mut normal_guard, depth + 1);
            }
            *target = target.merge(&raw);
        }
    }

    fn merge_face_ref(
        &self,
        face_ref: Value,
        target: &mut RuntimeFace,
        remapping: &FaceRemapping,
        stack: &mut MergeStack,
        depth: usize,
    ) {
        if depth >= face_ref::MAX_FACE_REF_DEPTH {
            return;
        }

        let face_ref = match face_ref::unwrap_filtered_face_ref_readonly(self.eval, face_ref) {
            face_ref::FilterResult::Spec(spec) => spec,
            face_ref::FilterResult::Invalid => return,
        };

        let symbol_mode = self.eval.symbol_mode();
        match face_ref::classify_face_ref(face_ref, symbol_mode) {
            face_ref::FaceRefKind::Empty => {}
            face_ref::FaceRefKind::Named(name) => {
                if let Ok(resolved) =
                    resolve_face_designator(self.eval, name, FaceAliasCyclePolicy::UseDefault)
                    && let Some(resolved_name) = resolved.name()
                {
                    self.merge_named_face_value(
                        resolved_name.symbol(),
                        resolved_name.name(),
                        target,
                        remapping,
                        stack,
                        depth,
                    );
                }
            }
            face_ref::FaceRefKind::LegacyColor { attr, color } => {
                if color.is_string() {
                    let inline = RuntimeFace::from_plist_realized_with_platform(
                        "--inline--",
                        &[attr.plist_keyword(), color],
                        self.tty_palette(),
                        self.eval.platform_colors(),
                    );
                    *target = target.merge(&inline);
                }
            }
            face_ref::FaceRefKind::Plist(plist) => {
                let items = face_ref::collect_plist_pairs(plist);
                if !items.is_empty() {
                    let mut inline = RuntimeFace::from_plist_realized_with_platform(
                        "--inline--",
                        &items,
                        self.tty_palette(),
                        self.eval.platform_colors(),
                    );
                    let inherit_ref = inline.inherit.take();
                    if let Some(inherit_ref) = inherit_ref {
                        self.merge_face_ref(inherit_ref, target, remapping, stack, depth + 1);
                    }
                    *target = target.merge(&inline);
                }
            }
            face_ref::FaceRefKind::List(list) => {
                // GNU `merge_face_ref` (`src/xfaces.c:3005-3014`): merge tail
                // first so earlier entries take precedence over later ones.
                let collected = face_ref::collect_face_ref_list(list, symbol_mode);
                for &elem in collected.elements.iter().rev() {
                    self.merge_face_ref(elem, target, remapping, stack, depth + 1);
                }
            }
        }
    }
}

/// Rebuild the display-facing runtime face cache from GNU-shaped frame-local
/// Lisp face vectors.
///
/// GNU stores face definitions as Lisp vectors in `frame->face_hash_table` and
/// realizes renderable `struct face` entries from those vectors during
/// redisplay. Neomacs still has a Rust `FaceTable` for the layout bridge; keep
/// it as a derived cache so redisplay follows the same ownership boundary.
#[doc(hidden)]
pub fn sync_runtime_face_table_from_frame_lisp_faces(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
) {
    realize_default_lisp_face_for_frame(eval, frame_id);
    // GNU realize_tty_face resolves every face color name through the tty
    // color table (map_tty_color, xfaces.c:6620); do the same for TTY frames
    // so the renderer paints the registered palette (xterm "white" is
    // 229,229,229, not X11 255,255,255), not rgb.txt.
    let tty = eval
        .frame_manager()
        .get(frame_id)
        .is_some_and(|f| f.window_system.is_none());
    let tty_palette = tty.then(|| build_tty_color_map(eval, frame_id));
    let resolver = match &tty_palette {
        Some(palette) => FaceColorResolver::TtyPalette {
            tty: palette,
            platform: eval.platform_colors(),
        },
        None => FaceColorResolver::for_gui(eval),
    };
    *eval.face_table_mut() =
        runtime_face_table_from_frame_lisp_faces_resolved(eval, frame_id, false, resolver);
    // The palette travels with the table: everything downstream that realizes
    // one more face -- an anonymous attribute plist from a text property, an
    // overlay, or `face-remapping-alist` -- must use the same one.
    if tty {
        let palette = snapshot_tty_color_alist(eval);
        eval.face_table_mut().set_tty_palette(palette);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FrameFaceInitial {
    Empty,
    SelectedBase,
}

#[cfg(test)]
fn ensure_global_lisp_face_vector(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    face_name: &str,
) -> Option<Value> {
    crate::emacs_core::xfaces::face_new_frame_defaults_vector(eval, face_name)
}

fn ensure_global_lisp_face_vector_by_symbol(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    face: ResolvedFaceName,
) -> Option<Value> {
    face_new_frame_defaults_vector_by_symbol(eval, face)
}

pub(crate) fn lookup_frame_lisp_face_vector(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    face_name: &str,
) -> Option<Value> {
    let table = eval.frame_manager().get(frame_id)?.face_hash_table();
    crate::emacs_core::xfaces::lookup_frame_face_hash_entry(
        table,
        Value::from_sym_id(intern(face_name)),
    )
}

/// Symbol-keyed frame face lookup for callers that already hold the interned
/// face symbol, avoiding the `&str` -> `Value::symbol` re-intern in
/// `lookup_frame_lisp_face_vector`. `key` must be an interned symbol `Value`.
fn lookup_frame_lisp_face_vector_by_symbol(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    key: Value,
) -> Option<Value> {
    let table = eval.frame_manager().get(frame_id)?.face_hash_table();
    crate::emacs_core::xfaces::lookup_frame_face_hash_entry(table, key)
}

/// Whether `face_ref` resolves to a named face available on `frame_id`.
///
/// Display code must ask the frame-local Lisp face table, rather than the
/// renderer's derived `FaceTable`: GNU's `merge_named_face` resolves aliases
/// and then consults the frame face hash while walking a `face` property.  Keep
/// that ownership boundary available to non-rendering display operations such
/// as `window-text-pixel-size` too.
fn display_named_face_exists(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    face_ref: Value,
) -> bool {
    let Ok(resolved) = resolve_face_designator(eval, face_ref, FaceAliasCyclePolicy::UseDefault)
    else {
        return false;
    };
    let Some(name) = resolved.name() else {
        return false;
    };

    // GNU `merge_named_face` consults the frame eq table. A same-named
    // uninterned symbol is not that key.
    lookup_frame_lisp_face_vector_by_symbol(eval, frame_id, name.symbol()).is_some()
}

/// Return invalid atomic face references nested in a display `face` value, in
/// GNU merge order.
///
/// `merge_face_ref` accepts an atomic named face, a list of face references,
/// or an attribute plist.  Lists are merged from right to left; attribute
/// plists only contain another face reference in `:inherit`.  Keeping that
/// grammar here prevents headless measurement from mistaking a valid plist for
/// one invalid face while preserving the order of GNU's diagnostics.
pub(crate) fn invalid_display_face_references(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    face_ref: Value,
) -> Vec<Value> {
    fn collect(
        eval: &neovm_eval::emacs_core::eval::Context,
        frame_id: FrameId,
        face_ref: Value,
        invalid: &mut Vec<Value>,
    ) {
        let symbol_mode = eval.symbol_mode();
        if face_ref.is_nil() {
            return;
        }
        if !face_ref.is_cons() {
            if !display_named_face_exists(eval, frame_id, face_ref) {
                invalid.push(face_ref);
            }
            return;
        }

        let first = face_ref.cons_car();
        // GNU merge_face_ref (xfaces.c:2727-2728) uses EQ for these two symbols.
        if face_id_eq(first, WellKnown::ForegroundColor.id(), symbol_mode)
            || face_id_eq(first, WellKnown::BackgroundColor.id(), symbol_mode)
        {
            return;
        }

        // GNU detects a plist by the name's first byte being ':' (xfaces.c:2749-2750),
        // which is not an EQ test.
        if first
            .as_symbol_name(symbol_mode)
            .is_some_and(|name| name.starts_with(':'))
        {
            let mut plist = face_ref;
            while plist.is_cons() && plist.cons_cdr().is_cons() {
                let keyword = plist.cons_car();
                let value = plist.cons_cdr().cons_car();
                if face_id_eq(keyword, lface_keyword_id(LFaceAttr::Inherit), symbol_mode) {
                    collect(eval, frame_id, value, invalid);
                }
                plist = plist.cons_cdr().cons_cdr();
            }
            return;
        }

        // Earlier list elements take precedence, so GNU merges and diagnoses
        // the tail before the head.
        collect(eval, frame_id, face_ref.cons_cdr(), invalid);
        collect(eval, frame_id, first, invalid);
    }

    let mut invalid = Vec::new();
    collect(eval, frame_id, face_ref, &mut invalid);
    invalid
}

pub(crate) fn ensure_frame_lisp_face_vector(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    face_name: &str,
    initial: FrameFaceInitial,
) -> Option<Value> {
    ensure_frame_lisp_face_vector_by_symbol(
        eval,
        frame_id,
        Value::from_sym_id(intern(face_name)),
        face_name,
        initial,
    )
}

/// [`ensure_frame_lisp_face_vector`] for callers that already hold the
/// face symbol (preserving uninterned symbol identity without re-interning).
fn ensure_frame_lisp_face_vector_by_symbol(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    face_sym: Value,
    face_name: &str,
    initial: FrameFaceInitial,
) -> Option<Value> {
    if let Some(vector) = lookup_frame_lisp_face_vector_by_symbol(eval, frame_id, face_sym) {
        return Some(vector);
    }
    let vector = match initial {
        FrameFaceInitial::Empty => make_lisp_face_vector(),
        FrameFaceInitial::SelectedBase => {
            match ResolvedFaceName::from_symbol(face_sym, eval.symbol_mode()) {
                Some(resolved) => make_lisp_face_vector_for_resolved(resolved, false),
                None => make_lisp_face_vector_for_domain(face_name, false),
            }
        }
    };
    let frame = eval.frame_manager_mut().get_mut(frame_id)?;
    crate::emacs_core::xfaces::upsert_frame_face_hash_entry(
        frame.face_hash_table(),
        face_sym,
        vector,
    );
    Some(vector)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontFaceRealizationTarget {
    NewFrameDefaults { reference_frame: FrameId },
    LiveFrame(FrameId),
}

impl FontFaceRealizationTarget {
    const fn reference_frame(self) -> FrameId {
        match self {
            Self::NewFrameDefaults { reference_frame } | Self::LiveFrame(reference_frame) => {
                reference_frame
            }
        }
    }

    const fn defaults_frame(self) -> bool {
        matches!(self, Self::NewFrameDefaults { .. })
    }
}

/// Mirror GNU's recursive `FRAME == 0` handling as an explicit target list.
/// Each live frame retains its own realization because its display metrics may
/// differ; new-frame defaults use the selected graphical frame as GNU does.
fn font_face_realization_targets(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_arg: Option<&Value>,
) -> Vec<FontFaceRealizationTarget> {
    let selected = super::window_cmds::ensure_selected_frame_id(eval);
    let supports_fonts = |frame_id| {
        eval.frame_manager().get(frame_id).is_some_and(|frame| {
            FrameFontRealization::for_frame(frame).stores_face_font_attributes()
        })
    };
    match frame_arg {
        Some(frame) if frame.is_t() => supports_fonts(selected)
            .then_some(FontFaceRealizationTarget::NewFrameDefaults {
                reference_frame: selected,
            })
            .into_iter()
            .collect(),
        Some(frame) if frame.as_fixnum() == Some(0) => {
            let mut live_frames = eval.frame_manager().frame_list();
            if let Some(index) = live_frames
                .iter()
                .position(|frame_id| *frame_id == selected)
            {
                live_frames.swap(0, index);
            }
            let mut targets = Vec::with_capacity(live_frames.len() + 1);
            if supports_fonts(selected) {
                targets.push(FontFaceRealizationTarget::NewFrameDefaults {
                    reference_frame: selected,
                });
            }
            targets.extend(
                live_frames
                    .into_iter()
                    .filter(|frame_id| supports_fonts(*frame_id))
                    .map(FontFaceRealizationTarget::LiveFrame),
            );
            targets
        }
        Some(frame) if live_frame_designator_in_state(&eval.frame_manager(), frame) => {
            let frame_id =
                frame_id_from_designator(frame).expect("live frame designator should decode");
            supports_fonts(frame_id)
                .then_some(FontFaceRealizationTarget::LiveFrame(frame_id))
                .into_iter()
                .collect()
        }
        None | Some(_) => supports_fonts(selected)
            .then_some(FontFaceRealizationTarget::LiveFrame(selected))
            .into_iter()
            .collect(),
    }
}

fn set_realized_font_for_target(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    target: FontFaceRealizationTarget,
    resolved_face: ResolvedFaceName,
    font_value: Value,
) -> Result<bool, Flow> {
    let face_symbol = resolved_face.symbol();
    let face_name = resolved_face.name();
    let vector = match target {
        FontFaceRealizationTarget::NewFrameDefaults { .. } => {
            ensure_global_lisp_face_vector_by_symbol(eval, resolved_face)
        }
        FontFaceRealizationTarget::LiveFrame(frame_id) => {
            let initial = if resolved_face.is_canonical() && is_known_lisp_face_name(face_name) {
                FrameFaceInitial::SelectedBase
            } else {
                FrameFaceInitial::Empty
            };
            ensure_frame_lisp_face_vector_by_symbol(eval, frame_id, face_symbol, face_name, initial)
        }
    };
    if let Some(vector) = vector {
        let (changed, _) = set_lisp_face_vector_attr_with_font_derivatives(
            face_name,
            vector,
            LFaceAttr::Font,
            font_value,
            font_value,
            eval.symbol_mode(),
        )?;
        return Ok(changed);
    }
    Ok(false)
}

fn normalize_face_attribute_name(
    attr: &Value,
    mode: neovm_value::tagged::SymbolMode,
) -> Result<LFaceAttr, Flow> {
    match attr.kind() {
        ValueKind::Symbol(_) | ValueKind::Nil | ValueKind::T => {}
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), *attr],
            ));
        }
    }

    // GNU xfaces.c:4247-4286 dispatches the attribute keyword with EQ.
    if let Some(attr) = lface_attr_eq(*attr, mode) {
        Ok(attr)
    } else if attr.is_nil() {
        Err(signal(
            "error",
            vec![Value::string("Invalid face attribute name")],
        ))
    } else {
        Err(signal(
            "error",
            vec![Value::string("Invalid face attribute name"), *attr],
        ))
    }
}

fn normalize_set_face_attribute_name(
    attr: &Value,
    mode: neovm_value::tagged::SymbolMode,
) -> Result<SetFaceAttr, Flow> {
    match attr.kind() {
        ValueKind::Symbol(_) | ValueKind::Nil | ValueKind::T => {}
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), *attr],
            ));
        }
    }

    if let Some(attr) = set_face_attr_eq(*attr, mode) {
        Ok(attr)
    } else if attr.is_nil() {
        Err(signal(
            "error",
            vec![Value::string("Invalid face attribute name")],
        ))
    } else {
        Err(signal(
            "error",
            vec![Value::string("Invalid face attribute name"), *attr],
        ))
    }
}

fn default_face_attribute_value(attr: LFaceAttr) -> Value {
    match attr {
        LFaceAttr::Family | LFaceAttr::Foundry => Value::string("default"),
        LFaceAttr::Height => Value::fixnum(1),
        LFaceAttr::Weight | LFaceAttr::Slant | LFaceAttr::Width => Value::symbol("normal"),
        LFaceAttr::Underline
        | LFaceAttr::Overline
        | LFaceAttr::StrikeThrough
        | LFaceAttr::Box
        | LFaceAttr::InverseVideo
        | LFaceAttr::Stipple
        | LFaceAttr::Inherit
        | LFaceAttr::Extend
        | LFaceAttr::Fontset => Value::NIL,
        LFaceAttr::Foreground => Value::string("unspecified-fg"),
        LFaceAttr::Background => Value::string("unspecified-bg"),
        LFaceAttr::DistantForeground | LFaceAttr::Font => unspecified_face_symbol(),
    }
}

/// GNU `internal-set-lisp-face-attribute`, QCinherit arm (src/xfaces.c):
/// signal when VALUE is FACE itself or reaches FACE through the faces it
/// inherits from (`face_inheritance_cycle').
fn check_face_inheritance_cycle(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    domain: Value,
    face: Value,
    value: Value,
) -> Result<(), Flow> {
    let mut visited = HashSet::default();
    if same_object(value, face, eval.symbol_mode())
        || face_inheritance_cycle(eval, domain, value, face, &mut visited)
    {
        return Err(signal(
            "error",
            vec![
                Value::string("Face inheritance results in inheritance cycle"),
                value,
            ],
        ));
    }
    Ok(())
}

/// GNU `face_inheritance_cycle' (src/xfaces.c): whether FACE, a face symbol
/// or a list of them, inherits from CHILD in DOMAIN. GNU never stores a
/// cycle, so it needs no guard; VISITED stops at a face already walked in
/// case an older cycle is still stored here.
fn face_inheritance_cycle(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    domain: Value,
    face: Value,
    child: Value,
    visited: &mut HashSet<usize>,
) -> bool {
    let members = if face.is_cons() {
        // Stop at a cons already seen, so that a circular list ends.
        let mut members = Vec::new();
        let mut conses = HashSet::default();
        let mut tail = face;
        while tail.is_cons() && conses.insert(tail.bits()) {
            members.push(tail.cons_car());
            tail = tail.cons_cdr();
        }
        members
    } else if face.is_symbol(eval.symbol_mode()) {
        vec![face]
    } else {
        return false;
    };
    for member in members {
        if !visited.insert(member.bits()) {
            continue;
        }
        // GNU stops at a member that is not a face (`get_lface_attributes'
        // failing).
        let Ok(parent) = builtin_internal_get_lisp_face_attribute(
            eval,
            &[member, Value::symbol(":inherit"), domain],
        ) else {
            return false;
        };
        if same_object(parent, member, eval.symbol_mode())
            || same_object(parent, child, eval.symbol_mode())
        {
            return true;
        }
        if !parent.is_nil()
            && !is_reset_like_face_attr_value(&parent, eval.symbol_mode())
            && face_inheritance_cycle(eval, domain, parent, child, visited)
        {
            return true;
        }
    }
    false
}

fn is_reset_like_face_attr_value(value: &Value, mode: neovm_value::tagged::SymbolMode) -> bool {
    // GNU `UNSPECIFIEDP` / `IGNORE_DEFFACE_P` / `RESET_P` (`src/xfaces.c:296-304`)
    // are `EQ` against the boot-time seeds. A same-named new symbol is an
    // ordinary value and must not skip attribute validation.
    classify_face_sentinel(*value, mode).is_some()
}

/// `internal-set-lisp-face-attribute`'s `:font` value check
/// (GNU `src/xfaces.c:3635-3664`, QCfont arm).  GNU runs it on the
/// new-frame-defaults pass (`FRAME` t, including the first half of
/// `FRAME` 0) and on window-system frames; the caller mirrors that guard.
/// A non-reset value must be a font-spec/entity/object or a name string
/// that parses into one.  `nil` is a plain non-font value and signals
/// "Invalid font or font-spec", not a reset.
fn validate_font_face_attr_value(value: &Value) -> Result<(), Flow> {
    if is_font(value) {
        return Ok(());
    }
    if value.is_string() {
        let name = font_string_text(value).unwrap_or_default();
        if font_spec_from_name(&name)?.is_some() {
            return Ok(());
        }
        return Err(signal_error_with_arg("Invalid font name", *value));
    }
    Err(signal_error_with_arg("Invalid font or font-spec", *value))
}

pub(crate) fn derived_face_attrs_from_font_value(value: &Value) -> Vec<(LFaceAttr, Value)> {
    if !is_font(value) {
        return Vec::new();
    }

    let unresolved_pixel_sized_font = is_font_spec(value) || is_font_entity(value);
    let Some(elems) = font_value_fields(value) else {
        return Vec::new();
    };
    let mut derived = Vec::new();

    for (field, attr) in [
        ("family", LFaceAttr::Family),
        ("foundry", LFaceAttr::Foundry),
    ] {
        if let Some(v) = font_vector_get_flexible(elems, field)
            && let Some(text) = font_value_text(&v)
        {
            derived.push((attr, Value::string(text)));
        }
    }

    for (field, attr) in [
        ("weight", LFaceAttr::Weight),
        ("slant", LFaceAttr::Slant),
        ("width", LFaceAttr::Width),
    ] {
        if let Some(v) = font_vector_get_flexible(elems, field) {
            derived.push((attr, v));
        }
    }

    if let Some(v) = font_vector_get_flexible(elems, "height") {
        derived.push((LFaceAttr::Height, v));
    } else if let Some(v) = font_vector_get_flexible(elems, "size") {
        match v.kind() {
            // An integer selector size is still in pixels. It has no
            // frame-independent face height; the opened font object supplies
            // that after resolution against the target frame.
            ValueKind::Fixnum(_) if unresolved_pixel_sized_font => {}
            // GNU floating selector sizes are points. The xfaces path stores
            // the whole-point value as tenths of a point.
            ValueKind::Float if unresolved_pixel_sized_font && v.xfloat() > 0.0 => {
                derived.push((LFaceAttr::Height, Value::fixnum(10 * (v.xfloat() as i64))));
            }
            _ => derived.push((LFaceAttr::Height, v)),
        }
    }

    derived
}

fn apply_derived_font_face_overrides_id(
    face: ResolvedFaceName,
    font_value: &Value,
    defaults_frame: bool,
) -> Result<(), Flow> {
    let face_name = face.name();
    for (attr_name, attr_value) in derived_face_attrs_from_font_value(font_value) {
        let (canonical_attr, canonical_value) =
            normalize_face_attr_for_set(face_name, SetFaceAttr::LFace(attr_name), attr_value)?;
        set_face_override_id(face.id(), canonical_attr, canonical_value, defaults_frame);
    }
    Ok(())
}

fn lisp_face_attribute_base_value(face: &str, attr: LFaceAttr, defaults_frame: bool) -> Value {
    // Missing overrides are the same object the lface vector was filled with:
    // the boot-time `unspecified` seed, not a fresh intern of the spelling.
    // `get_face_override` then agrees with `AREF` of that slot.
    if defaults_frame {
        return unspecified_face_symbol();
    }
    if face == "default" {
        return default_face_attribute_value(attr);
    }
    match (face, attr) {
        ("bold", LFaceAttr::Weight) => Value::symbol("bold"),
        ("italic", LFaceAttr::Slant) => Value::symbol("italic"),
        ("underline", LFaceAttr::Underline) => Value::T,
        ("highlight", LFaceAttr::InverseVideo) => Value::T,
        ("region", LFaceAttr::InverseVideo) => Value::T,
        ("mode-line", LFaceAttr::InverseVideo) => Value::T,
        ("mode-line-active", LFaceAttr::Inherit) => Value::symbol("mode-line"),
        ("mode-line-highlight", LFaceAttr::Inherit) => Value::symbol("highlight"),
        ("mode-line-emphasis", LFaceAttr::Weight) => Value::symbol("bold"),
        ("mode-line-buffer-id", LFaceAttr::Weight) => Value::symbol("bold"),
        ("mode-line-inactive", LFaceAttr::Inherit) => Value::symbol("mode-line"),
        ("header-line", LFaceAttr::Inherit) => Value::symbol("mode-line"),
        ("header-line-highlight", LFaceAttr::Inherit) => Value::symbol("mode-line-highlight"),
        ("header-line-active", LFaceAttr::Inherit) => Value::symbol("header-line"),
        ("header-line-inactive", LFaceAttr::Inherit) => Value::symbol("header-line"),
        ("fringe", LFaceAttr::Background) => Value::string("gray"),
        ("cursor", LFaceAttr::Background) => Value::string("white"),
        ("vertical-border", LFaceAttr::Inherit) => Value::symbol("mode-line-inactive"),
        ("tool-bar", LFaceAttr::Foreground) => Value::string("black"),
        ("tool-bar", LFaceAttr::Box) => Value::symbol("t"),
        ("tab-bar", LFaceAttr::Inherit) => Value::symbol("variable-pitch"),
        ("tab-line", LFaceAttr::Inherit) => Value::symbol("variable-pitch"),
        _ => unspecified_face_symbol(),
    }
}

fn lisp_face_attribute_value(face: &str, attr: LFaceAttr, defaults_frame: bool) -> Value {
    if let Some(value) = get_face_override(face, attr, defaults_frame) {
        return value;
    }
    lisp_face_attribute_base_value(face, attr, defaults_frame)
}

fn lisp_face_attribute_value_for_resolved(
    face: ResolvedFaceName,
    attr: LFaceAttr,
    defaults_frame: bool,
) -> Value {
    if let Some(value) = get_face_override_id(face.id(), attr, defaults_frame) {
        return value;
    }
    if face.is_canonical() {
        lisp_face_attribute_base_value(face.name(), attr, defaults_frame)
    } else {
        unspecified_face_symbol()
    }
}

fn resolve_known_face_name_for_compare(
    eval: &neovm_eval::emacs_core::eval::Context,
    face: &Value,
    defaults_frame: bool,
) -> Result<ResolvedFaceName, Flow> {
    match resolve_face_designator(eval, *face, FaceAliasCyclePolicy::Signal)? {
        ResolvedFaceDesignator::Symbol(name) | ResolvedFaceDesignator::String(name) => {
            if face_exists_for_domain(name, defaults_frame) {
                Ok(name)
            } else {
                Err(invalid_face_error(name.symbol()))
            }
        }
        ResolvedFaceDesignator::Other(_) => Err(invalid_face_error(*face)),
    }
}

fn face_attr_value_name(attr: &Value) -> Result<SymId, Flow> {
    match attr.kind() {
        ValueKind::Symbol(id) => {
            let s = resolve_sym(id);
            if s.starts_with(':') {
                Ok(face_attr_id(s))
            } else {
                Ok(face_attr_id(&format!(":{s}")))
            }
        }
        ValueKind::Nil => Ok(face_attr_id("nil")),
        ValueKind::T => Ok(face_attr_id("t")),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *attr],
        )),
    }
}

fn frame_defaults_flag(frames: &FrameManager, frame: Option<&Value>) -> Result<bool, Flow> {
    match frame {
        None => Ok(false),
        Some(v) if v.is_nil() => Ok(false),
        Some(v) if v.is_t() => Ok(true),
        Some(v) if live_frame_designator_in_state(frames, v) => Ok(false),
        Some(v) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *v],
        )),
    }
}

fn proper_list_to_vec_or_listp_error(value: &Value) -> Result<Vec<Value>, Flow> {
    let mut out = Vec::new();
    let mut cursor = *value;
    loop {
        match cursor.kind() {
            ValueKind::Nil => return Ok(out),
            ValueKind::Cons => {
                let cell_car = cursor.cons_car();
                let cell_cdr = cursor.cons_cdr();
                out.push(cell_car);
                cursor = cell_cdr;
            }
            _other => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("listp"), cursor],
                ));
            }
        }
    }
}

fn check_non_empty_string(value: &Value, empty_message: &str) -> Result<(), Flow> {
    match value.kind() {
        ValueKind::String => {
            if value
                .as_lisp_string()
                .expect("ValueKind::String must carry LispString payload")
                .is_empty()
            {
                Err(signal("error", vec![Value::string(empty_message), *value]))
            } else {
                Ok(())
            }
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
    }
}

fn symbol_name_or_type_error(value: &Value) -> Result<String, Flow> {
    match value.kind() {
        ValueKind::Nil => Ok("nil".to_string()),
        ValueKind::T => Ok("t".to_string()),
        ValueKind::Symbol(id) => Ok(resolve_sym(id).to_owned()),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *value],
        )),
    }
}

fn normalize_face_attr_for_set(
    face_name: &str,
    attr: SetFaceAttr,
    value: Value,
) -> Result<(LFaceAttr, Value), Flow> {
    normalize_face_attr_for_set_with_eval(None, face_name == "default", attr, value)
}

fn merge_face_height_value(
    eval: Option<&mut neovm_eval::emacs_core::eval::Context>,
    from: Value,
    to: Value,
    invalid: Value,
) -> Value {
    let mode = eval
        .as_deref()
        .map(|ctx| ctx.symbol_mode())
        .unwrap_or(neovm_value::tagged::SymbolMode::Bare);
    match from.kind() {
        ValueKind::Fixnum(_) => from,
        ValueKind::Float => match to.kind() {
            ValueKind::Fixnum(height) => Value::from_fixnum(height::gnu_height_merge_fixnum(
                from.xfloat() * height as f64,
            )),
            ValueKind::Float => Value::make_float(from.xfloat() * to.xfloat()),
            _ if is_reset_like_face_attr_value(&to, mode) => from,
            _ => invalid,
        },
        _ => {
            let Some(eval) = eval else {
                return invalid;
            };
            match eval.funcall_general(from, vec![to]) {
                Ok(result) if !to.is_fixnum() || result.is_fixnum() => result,
                Ok(_) | Err(_) => invalid,
            }
        }
    }
}

fn normalize_face_attr_for_set_with_eval(
    eval: Option<&mut neovm_eval::emacs_core::eval::Context>,
    is_default_face: bool,
    attr: SetFaceAttr,
    value: Value,
) -> Result<(LFaceAttr, Value), Flow> {
    let attr_name = match attr {
        SetFaceAttr::LFace(attr) => attr.keyword(),
        SetFaceAttr::Alias(alias) => alias.keyword(),
    };
    let mode = eval
        .as_deref()
        .map(|ctx| ctx.symbol_mode())
        .unwrap_or(neovm_value::tagged::SymbolMode::Bare);
    let mut normalized = match attr_name {
        ":foreground" | ":background" | ":distant-foreground" if value.is_nil() => {
            // GNU `HANDLE_INVALID_NIL_VALUE` assigns `Qunspecified` (`src/xfaces.c:3214`).
            unspecified_face_symbol()
        }
        _ => value,
    };
    let is_reset_like = is_reset_like_face_attr_value(&normalized, mode);

    match attr_name {
        ":family" | ":foundry" => {
            if !is_reset_like {
                match normalized.kind() {
                    ValueKind::String
                        if !normalized
                            .as_lisp_string()
                            .expect("ValueKind::String must carry LispString payload")
                            .is_empty() => {}
                    ValueKind::String => {
                        let msg = if attr_name == ":family" {
                            "Invalid face family"
                        } else {
                            "Invalid face foundry"
                        };
                        return Err(signal("error", vec![Value::string(msg), normalized]));
                    }
                    _ => {
                        return Err(signal(
                            LispCondition::WrongTypeArgument,
                            vec![Value::symbol("stringp"), normalized],
                        ));
                    }
                }
            }
        }
        ":height" => {
            if !is_reset_like {
                let valid = match height::NumericFaceHeight::try_from(normalized) {
                    Ok(height::NumericFaceHeight::Absolute(_)) => true,
                    Ok(height::NumericFaceHeight::Relative(_)) => !is_default_face,
                    Err(height::FaceHeightError::InvalidNumericHeight)
                        if is_default_face || normalized.is_number() =>
                    {
                        false
                    }
                    Err(height::FaceHeightError::InvalidNumericHeight) => {
                        let test = merge_face_height_value(
                            eval,
                            normalized,
                            Value::fixnum(10),
                            Value::NIL,
                        );
                        test.as_int().is_some_and(|height| height > 0)
                    }
                    Err(height::FaceHeightError::BackendRange) => false,
                };
                if !valid {
                    let message = if is_default_face {
                        "Default face height not absolute and positive"
                    } else {
                        "Face height does not produce a positive integer"
                    };
                    return Err(signal(
                        LispCondition::Error,
                        vec![Value::string(message), normalized],
                    ));
                }
            }
        }
        ":weight" => {
            if !is_reset_like {
                let sym = symbol_name_or_type_error(&normalized)?;
                if !valid_face_weight_symbol(&sym) {
                    return Err(signal(
                        "error",
                        vec![Value::string("Invalid face weight"), normalized],
                    ));
                }
            }
        }
        ":slant" => {
            if !is_reset_like {
                let sym = symbol_name_or_type_error(&normalized)?;
                if !valid_face_slant_symbol(&sym) {
                    return Err(signal(
                        "error",
                        vec![Value::string("Invalid face slant"), normalized],
                    ));
                }
            }
        }
        ":width" => {
            if !is_reset_like {
                let sym = symbol_name_or_type_error(&normalized)?;
                if !valid_face_width_symbol(&sym) {
                    return Err(signal(
                        "error",
                        vec![Value::string("Invalid face width"), normalized],
                    ));
                }
            }
        }
        ":foreground" | ":background" | ":distant-foreground" => {
            if !is_reset_like {
                // Doom themes and some Emacs themes store colours as cons cells
                // (dark . light).  Resolve to a plain string so downstream
                // consumers (lisp_value_to_face_attr) receive a valid colour.
                if let ValueKind::Cons = normalized.kind() {
                    normalized = normalized.cons_car();
                }
                let check_msg = match attr_name {
                    ":foreground" => "Empty foreground color value",
                    ":background" => "Empty background color value",
                    _ => "Empty distant-foreground color value",
                };
                check_non_empty_string(&normalized, check_msg)?;
            }
        }
        ":inverse-video" => {
            if !is_reset_like {
                let sym = symbol_name_or_type_error(&normalized)?;
                if sym != "t" && sym != "nil" {
                    return Err(signal(
                        "error",
                        vec![
                            Value::string("Invalid inverse-video face attribute value"),
                            normalized,
                        ],
                    ));
                }
            }
        }
        ":extend" => {
            if !is_reset_like {
                let sym = symbol_name_or_type_error(&normalized)?;
                if sym != "t" && sym != "nil" {
                    return Err(signal(
                        "error",
                        vec![
                            Value::string("Invalid extend face attribute value"),
                            normalized,
                        ],
                    ));
                }
            }
        }
        ":underline" => {
            if !is_reset_like && !valid_face_underline_value(normalized, mode) {
                return Err(signal(
                    "error",
                    vec![Value::string("Invalid face underline"), normalized],
                ));
            }
        }
        ":box" => {
            // GNU xfaces.c `internal-set-lisp-face-attribute` (QCbox arm):
            // `t` means a simple box of width 1 in the face's foreground
            // color and is canonicalized to the fixnum 1 *before* validation
            // and storage, so `face-attribute` later reports 1, not t.
            if normalized == Value::T {
                normalized = Value::fixnum(1);
            }
            if !is_reset_like && !valid_face_box_value(normalized, mode) {
                return Err(signal(
                    "error",
                    vec![Value::string("Invalid face box"), normalized],
                ));
            }
        }
        ":stipple" => {
            // GNU `internal-set-lisp-face-attribute`, QCstipple arm
            // (src/xfaces.c:3612-3624): nil or a `bitmap-spec-p` value.
            // `signal_error` spreads a proper-list value into the data.
            if !is_reset_like
                && !normalized.is_nil()
                && !neovm_eval::emacs_core::builtins::bitmap_spec_p(normalized)
            {
                return Err(neovm_value::error::signal_error_with_arg(
                    "Invalid stipple attribute",
                    normalized,
                ));
            }
        }
        ":inherit" => {
            // Accept any face_ref: nil / symbol / list of face_refs /
            // plist of attributes. Matches GNU `merge_face_ref`
            // (xfaces.c:2700-3025) which accepts any value and
            // dispatches by shape at resolution time.
            let valid = matches!(
                normalized.kind(),
                ValueKind::Nil | ValueKind::T | ValueKind::Symbol(_) | ValueKind::Cons
            );
            if !valid {
                let mut payload = vec![Value::string("Invalid face inheritance")];
                payload.push(normalized);
                return Err(signal("error", payload));
            }
        }
        ":bold" => {
            let mapped = if normalized.is_nil() {
                Value::symbol("normal")
            } else {
                Value::symbol("bold")
            };
            return Ok((LFaceAttr::Weight, mapped));
        }
        ":italic" => {
            let mapped = if normalized.is_nil() {
                Value::symbol("normal")
            } else {
                Value::symbol("italic")
            };
            return Ok((LFaceAttr::Slant, mapped));
        }
        _ => {}
    }

    match attr {
        SetFaceAttr::LFace(attr) => Ok((attr, normalized)),
        SetFaceAttr::Alias(_) => unreachable!("aliases returned above"),
    }
}

/// `(internal-lisp-face-p FACE &optional FRAME)` -- return a face descriptor
/// vector for known faces, nil otherwise.
#[doc(hidden)]
pub fn builtin_internal_lisp_face_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("internal-lisp-face-p", &args, 1)?;
    expect_max_args("internal-lisp-face-p", &args, 2)?;

    // GNU `Finternal_lisp_face_p` (xfaces.c:3120-3141): resolve aliases, then
    // `Fgethash` the symbol object. A miss is nil. Strings are interned by
    // `resolve_face_name`; a symbol is not. No name fallback and no insert.
    let resolved = resolve_face_designator(eval, args[0], FaceAliasCyclePolicy::Signal)?;
    let key = resolved.name().map(ResolvedFaceName::symbol);

    if let Some(frame) = args.get(1)
        && !frame.is_nil()
    {
        if !live_frame_designator_in_state(&eval.frame_manager(), frame) {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), *frame],
            ));
        }
        let frame_id = frame_id_from_designator(frame)
            .expect("live frame designator should decode to frame id");
        return Ok(key
            .and_then(|k| lookup_frame_lisp_face_vector_by_symbol(eval, frame_id, k))
            .unwrap_or(Value::NIL));
    }

    // Null-frame (or omitted-frame) global path.
    Ok(key
        .and_then(|k| crate::emacs_core::xfaces::lookup_face_new_frame_defaults_vector(eval, k))
        .unwrap_or(Value::NIL))
}

/// Eval-backed version of `internal-make-lisp-face` that also ensures the face
/// exists in the evaluator's `FaceTable`.
#[doc(hidden)]
pub fn builtin_internal_make_lisp_face(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("internal-make-lisp-face", &args, 1)?;
    expect_max_args("internal-make-lisp-face", &args, 2)?;
    let _ = require_symbol_face_name(&args[0])?;
    let resolved = resolve_face_designator(eval, args[0], FaceAliasCyclePolicy::UseDefault)?
        .name()
        .expect("a required symbol resolves to a named face");
    if let Some(frame) = args.get(1)
        && !frame.is_nil()
        && !live_frame_designator_in_state(&eval.frame_manager(), frame)
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *frame],
        ));
    }
    mark_created_lisp_face_id(resolved.id(), resolved.name());
    ensure_lisp_face_id_property_by_symbol(eval, resolved)?;
    let _ = ensure_global_lisp_face_vector_by_symbol(eval, resolved);
    let result = if let Some(frame) = args.get(1).filter(|frame| !frame.is_nil()) {
        let frame_id = frame_id_from_designator(frame)
            .expect("validated frame designator should decode to frame id");
        let vector = ensure_frame_lisp_face_vector_by_symbol(
            eval,
            frame_id,
            resolved.symbol(),
            resolved.name(),
            FrameFaceInitial::Empty,
        )
        .unwrap_or_else(make_lisp_face_vector);
        reset_lisp_face_vector(vector);
        clear_face_overrides_id(resolved.id(), false);
        vector
    } else {
        let vector = ensure_global_lisp_face_vector_by_symbol(eval, resolved)
            .unwrap_or_else(make_lisp_face_vector);
        reset_lisp_face_vector(vector);
        clear_face_overrides_id(resolved.id(), true);
        vector
    };
    eval.face_table_mut()
        .ensure_face_symbol(resolved.symbol(), resolved.name());
    let local_frame = args
        .get(1)
        .filter(|frame| !frame.is_nil())
        .and_then(frame_id_from_designator);
    let frames: Vec<FrameId> = local_frame.into_iter().collect();
    let scope = if frames.is_empty() {
        realization::FaceChangeScope::AllFrames
    } else {
        realization::FaceChangeScope::Frames(&frames)
    };
    realization::record_face_symbol_change(eval, resolved, scope);
    Ok(result)
}

/// Eval-backed version of `internal-copy-lisp-face`.
///
/// The copied Lisp vector remains authoritative; redisplay derives its
/// runtime representation after observing `face_change_count`.
#[doc(hidden)]
pub fn builtin_internal_copy_lisp_face(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal-copy-lisp-face", &args, 4)?;
    let _ = require_symbol_face_name(&args[0])?;
    let _ = require_symbol_face_name(&args[1])?;
    let to_face = resolve_face_designator(eval, args[1], FaceAliasCyclePolicy::UseDefault)?
        .name()
        .expect("a required symbol resolves to a named face");
    let copy_defaults_domain = args[2].is_t();
    if !copy_defaults_domain && !live_frame_designator_in_state(&eval.frame_manager(), &args[2]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), args[2]],
        ));
    }
    if !copy_defaults_domain
        && !args[3].is_nil()
        && !live_frame_designator_in_state(&eval.frame_manager(), &args[3])
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), args[3]],
        ));
    }
    let from_face = resolve_copy_source_face_symbol(eval, &args[0], copy_defaults_domain)?;
    mark_created_lisp_face_id(to_face.id(), to_face.name());
    ensure_lisp_face_id_property_by_symbol(eval, to_face)?;
    let _ = ensure_global_lisp_face_vector_by_symbol(eval, to_face);
    let (src_vector, dst_vector, defaults_frame) = if copy_defaults_domain {
        let src_vector = ensure_global_lisp_face_vector_by_symbol(eval, from_face)
            .ok_or_else(|| invalid_face_error(args[0]))?;
        let dst_vector = ensure_global_lisp_face_vector_by_symbol(eval, to_face)
            .unwrap_or_else(make_lisp_face_vector);
        (src_vector, dst_vector, true)
    } else {
        let frame_id = frame_id_from_designator(&args[2])
            .expect("validated frame designator should decode to frame id");
        let new_frame_id = if args[3].is_nil() {
            frame_id
        } else {
            frame_id_from_designator(&args[3])
                .expect("validated frame designator should decode to frame id")
        };
        let src_vector = ensure_frame_lisp_face_vector_by_symbol(
            eval,
            frame_id,
            from_face.symbol(),
            from_face.name(),
            FrameFaceInitial::SelectedBase,
        )
        .ok_or_else(|| invalid_face_error(args[0]))?;
        let dst_vector = ensure_frame_lisp_face_vector_by_symbol(
            eval,
            new_frame_id,
            to_face.symbol(),
            to_face.name(),
            FrameFaceInitial::Empty,
        )
        .unwrap_or_else(make_lisp_face_vector);
        (src_vector, dst_vector, false)
    };
    // GNU vcopy (`src/xfaces.c:3183`) keeps `:ignore-defface` in the defaults
    // vector. The public getter, not the copy, presents that slot as
    // `unspecified` (`src/xfaces.c:4288-4289`).
    copy_lisp_face_vector_slots(src_vector, dst_vector);
    sync_face_overrides_from_lisp_face_vector_id(
        to_face.id(),
        dst_vector,
        defaults_frame,
        eval.symbol_mode(),
    );

    let result = args[1];

    // GNU `Finternal_copy_lisp_face` with FRAME t writes only the global
    // definition (`src/xfaces.c:3163-3169`). That does not change an existing
    // frame's lface, so it does not change that frame's mask. A copy onto a
    // live frame's `default` face does write the vector, and the mask has to
    // follow those slots or the next font treats a copied family as unset.
    let local_frame = if copy_defaults_domain {
        None
    } else {
        frame_id_from_designator(if args[3].is_nil() { &args[2] } else { &args[3] })
    };
    if to_face.is_canonical_named("default")
        && let Some(frame_id) = local_frame
    {
        sync_explicit_default_font_attrs_from_vector(eval, frame_id, dst_vector);
    }
    let frames: Vec<FrameId> = local_frame.into_iter().collect();
    let scope = if copy_defaults_domain {
        realization::FaceChangeScope::AllFrames
    } else {
        realization::FaceChangeScope::Frames(&frames)
    };
    realization::record_face_symbol_change(eval, to_face, scope);

    Ok(result)
}

/// Eval-backed version of `internal-set-lisp-face-attribute`.
///
/// Like GNU Emacs' `Finternal_set_lisp_face_attribute`, this mutates the
/// authoritative Lisp face specification and marks face state changed.  It
/// deliberately does not materialize the display-facing `FaceTable` or a
/// per-frame runtime face: redisplay owns those derived representations.
#[doc(hidden)]
pub fn builtin_internal_set_lisp_face_attribute(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    // Pure logic (FACE_ATTR_STATE storage + validation)
    expect_min_args("internal-set-lisp-face-attribute", &args, 3)?;
    expect_max_args("internal-set-lisp-face-attribute", &args, 4)?;
    let face = &args[0];
    let _ = require_symbol_face_name(face)?;
    let resolved_face = resolve_face_designator(eval, *face, FaceAliasCyclePolicy::Signal)?
        .name()
        .expect("a required symbol resolves to a named face");
    let face_name = resolved_face.name().to_owned();
    let face_symbol = resolved_face.symbol();
    // The chain below is id-keyed throughout; resolve the SymId once instead
    // of re-interning `face_name` at every registry touch (12,788 calls
    // during a batch startup's defface processing paid 3-5 interns each).
    let face_id = face_symbol
        .as_symbol_id(symbol_mode)
        .expect("a required symbol face resolves to a symbol");
    let attr_name = normalize_set_face_attribute_name(&args[1], symbol_mode)?;
    let value = args[2];
    if let Some(frame) = args.get(3)
        && !frame.is_nil()
        && !frame.is_t()
        && frame.as_fixnum() != Some(0)
        && !live_frame_designator_in_state(&eval.frame_manager(), frame)
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *frame],
        ));
    }

    let mut opened_fonts = Vec::new();
    let mut changed_live_frames = Vec::new();
    {
        let mut apply_set = |defaults_frame: bool| -> Result<(), Flow> {
            if defaults_frame {
                if !face_exists_for_domain_id(face_id, &face_name, true) {
                    return Err(invalid_face_error(if face.is_nil() {
                        Value::NIL
                    } else {
                        face_symbol
                    }));
                }
            } else if !face_exists_for_domain_id(face_id, &face_name, false) {
                mark_selected_created_lisp_face_id(face_id);
                mark_created_lisp_face_id(face_id, &face_name);
                // GNU Emacs `Finternal_set_lisp_face_attribute` calls
                // `lface_from_face_name` which calls `Finternal_make_lisp_face`,
                // which stores the internal face ID as the symbol's `face`
                // property.  Without this `check-face` / `face-id` fail.
                ensure_lisp_face_id_property_by_symbol(eval, resolved_face)?;
            }

            if attr_name == SetFaceAttr::LFace(LFaceAttr::Inherit) {
                // The face vectors GNU checks: the new-frame defaults, or each
                // frame the value is stored in. For FRAME 0, GNU calls the
                // setter once per live frame, so each frame is checked.
                let domains = if defaults_frame {
                    vec![Value::T]
                } else {
                    match args.get(3) {
                        Some(v) if v.as_fixnum() == Some(0) => eval
                            .frame_manager()
                            .frame_list()
                            .into_iter()
                            .map(|frame_id| Value::make_frame(frame_id.0))
                            .collect(),
                        Some(frame)
                            if live_frame_designator_in_state(&eval.frame_manager(), frame) =>
                        {
                            vec![*frame]
                        }
                        _ => vec![Value::NIL],
                    }
                };
                for domain in domains {
                    check_face_inheritance_cycle(eval, domain, face_symbol, value)?;
                }
            }
            let (canonical_attr, mut canonical_value) = normalize_face_attr_for_set_with_eval(
                Some(eval),
                resolved_face.is_canonical_named("default"),
                attr_name,
                value,
            )?;
            // GNU Emacs: when updating face--new-frame-defaults, convert
            // `unspecified' to `:ignore-defface' so the defface spec
            // doesn't override the explicitly unspecified value
            // (xfaces.c:3262, Finternal_set_lisp_face_attribute).
            if defaults_frame
                && face_value_is_sentinel(canonical_value, FaceSentinel::Unspecified, symbol_mode)
            {
                // xfaces.c:3262: only the boot-time `Qunspecified` becomes
                // `QCignore_defface` in the new-frame defaults.
                canonical_value = ignore_defface_symbol();
            }

            let mut live_frame_ids = if defaults_frame {
                None
            } else {
                Some(match args.get(3) {
                    Some(v) if v.as_fixnum() == Some(0) => eval.frame_manager().frame_list(),
                    Some(frame) if live_frame_designator_in_state(&eval.frame_manager(), frame) => {
                        frame_id_from_designator(frame)
                            .map(|frame_id| vec![frame_id])
                            .unwrap_or_default()
                    }
                    _ => vec![super::window_cmds::ensure_selected_frame_id(eval)],
                })
            };
            if matches!(canonical_attr, LFaceAttr::Font | LFaceAttr::Fontset)
                && let Some(frame_ids) = live_frame_ids.as_mut()
            {
                frame_ids.retain(|frame_id| {
                    eval.frame_manager().get(*frame_id).is_some_and(|frame| {
                        FrameFontRealization::for_frame(frame).stores_face_font_attributes()
                    })
                });
                if frame_ids.is_empty() {
                    // GNU's QCfont/QCfontset arms are guarded by
                    // FRAME_WINDOW_P.  A live terminal accepts the call but
                    // leaves its Lisp face vector untouched.
                    return Ok(());
                }
            }

            if canonical_attr == LFaceAttr::Fontset
                && !face_value_is_sentinel(canonical_value, FaceSentinel::Reset, symbol_mode)
            {
                // GNU `Finternal_set_lisp_face_attribute` QCfontset arm
                // (`src/xfaces.c:3698-3715`) calls `Fquery_fontset (value, Qnil)`
                // for every value other than `reset`. `Fquery_fontset` runs
                // `check_window_system (NULL)` (which checks `display_available()`,
                // i.e. any live window-system display, not just the selected frame)
                // and `CHECK_STRING (pattern)`, and a nil result signals
                // `(error "Invalid fontset name" value)`.
                super::display::DisplayConnection::require(eval)?;
                let Some(ls) = canonical_value.as_lisp_string() else {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("stringp"), canonical_value],
                    ));
                };
                let pattern = neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes());
                let resolved = if pattern.is_empty() {
                    None
                } else {
                    super::fontset::query_fontset_registry(&pattern, false)
                };
                let Some(canonical_name) = resolved else {
                    return Err(signal(
                        "error",
                        vec![Value::string("Invalid fontset name"), canonical_value],
                    ));
                };
                canonical_value = Value::string(canonical_name);
            }

            // GNU's QCfont arm validates whenever it runs: always on the
            // new-frame-defaults pass (FRAME t, and the first half of FRAME
            // 0), and on live frames only when they have a window system --
            // terminal live frames returned above before touching their
            // face vector.  This is also why `(set-face-font FACE nil)
            // signals on a terminal in GNU despite the window-system guard.
            if canonical_attr == LFaceAttr::Font
                && !is_reset_like_face_attr_value(&canonical_value, symbol_mode)
                && canonical_value.is_string()
            {
                // GNU `src/xfaces.c:3656-3661`: a string naming a fontset is
                // its ASCII font, so `(set-frame-font "fontset-foo")` opens
                // that font rather than a family called `fontset-foo`.
                let name = font_string_text(&canonical_value).unwrap_or_default();
                if let Some(fontset) = super::fontset::query_fontset_ascii(&name)
                    && let Some(ascii) = fontset.ascii
                {
                    canonical_value = Value::string(ascii);
                }
            }
            if canonical_attr == LFaceAttr::Font
                && !is_reset_like_face_attr_value(&canonical_value, symbol_mode)
            {
                validate_font_face_attr_value(&canonical_value)?;
                if defaults_frame {
                    let selected = super::window_cmds::ensure_selected_frame_id(eval);
                    if eval.frame_manager().get(selected).is_none_or(|frame| {
                        !FrameFontRealization::for_frame(frame).stores_face_font_attributes()
                    }) {
                        // GNU xfaces.c:3671-3698 validates FRAME=t against the
                        // selected frame, then neither opens nor stores a font
                        // when that reference frame is a TTY. Reset sentinels
                        // take the separate storage arm and bypass this gate.
                        return Ok(());
                    }
                }
            }

            // GNU opens :font after validation and before set_lface_from_font
            // writes attributes (xfaces.c:3675-3698). Retain the opened object
            // for publication so a native miss leaves this domain untouched.
            if canonical_attr == LFaceAttr::Font {
                for target in font_face_realization_targets(eval, args.get(3))
                    .into_iter()
                    .filter(|target| target.defaults_frame() == defaults_frame)
                {
                    let resolution = if is_reset_like_face_attr_value(&canonical_value, symbol_mode)
                    {
                        super::font::LiveFrameFontResolution {
                            font_value: canonical_value,
                        }
                    } else {
                        // GNU `set-face-attribute :font` (`src/xfaces.c:3681-3685`)
                        // calls `font_load_for_lface (f1, attrs, value)`, so a
                        // spec without an explicit size or style inherits the
                        // target face's current lface attributes (e.g. `:height`).
                        let lface = match target {
                            FontFaceRealizationTarget::LiveFrame(frame_id) => {
                                lookup_frame_lisp_face_vector_by_symbol(eval, frame_id, face_symbol)
                            }
                            FontFaceRealizationTarget::NewFrameDefaults { .. } => {
                                ensure_global_lisp_face_vector_by_symbol(eval, resolved_face)
                            }
                        }
                        .map(|vector| runtime_face_from_lisp_face_vector(&face_name, vector));
                        super::font::try_resolve_live_frame_font_request_with_lface(
                            eval,
                            target.reference_frame(),
                            &canonical_value,
                            lface.as_ref(),
                        )?
                        .map_err(|unavailable| {
                            signal(
                                "error",
                                vec![Value::string("Font not available"), unavailable.spec],
                            )
                        })?
                    };
                    opened_fonts.push((target, resolution));
                }
            }

            set_face_override_id(face_id, canonical_attr, canonical_value, defaults_frame);
            if defaults_frame {
                if let Some(vector) = ensure_global_lisp_face_vector_by_symbol(eval, resolved_face)
                {
                    let (_, cleared_font) = set_lisp_face_vector_attr_with_font_derivatives(
                        &face_name,
                        vector,
                        canonical_attr,
                        canonical_value,
                        canonical_value,
                        symbol_mode,
                    )?;
                    if let Some(cleared) = cleared_font {
                        set_face_override_id(face_id, LFaceAttr::Font, cleared, true);
                    }
                }
            } else {
                let frame_ids = live_frame_ids.expect("live mutation target must have frame IDs");
                let initial = if resolved_face.is_canonical() && is_known_lisp_face_name(&face_name)
                {
                    FrameFaceInitial::SelectedBase
                } else {
                    FrameFaceInitial::Empty
                };
                let mut published_cleared_font = false;
                for frame_id in frame_ids {
                    if let Some(vector) = ensure_frame_lisp_face_vector_by_symbol(
                        eval,
                        frame_id,
                        face_symbol,
                        &face_name,
                        initial,
                    ) {
                        let (changed, cleared_font) =
                            set_lisp_face_vector_attr_with_font_derivatives(
                                &face_name,
                                vector,
                                canonical_attr,
                                canonical_value,
                                canonical_value,
                                symbol_mode,
                            )?;
                        if let Some(cleared) = cleared_font
                            && !published_cleared_font
                        {
                            set_face_override_id(face_id, LFaceAttr::Font, cleared, false);
                            published_cleared_font = true;
                        }
                        if changed && !changed_live_frames.contains(&frame_id) {
                            changed_live_frames.push(frame_id);
                        }
                        if resolved_face.is_canonical_named("default") {
                            note_explicit_default_font_attr(
                                eval,
                                frame_id,
                                canonical_attr,
                                canonical_value,
                            );
                        }
                    }
                }
            }
            if canonical_attr == LFaceAttr::Font
                && !is_reset_like_face_attr_value(&canonical_value, symbol_mode)
            {
                apply_derived_font_face_overrides_id(
                    resolved_face,
                    &canonical_value,
                    defaults_frame,
                )?;
            }
            Ok(())
        };

        match args.get(3) {
            None => apply_set(false)?,
            Some(v) if v.is_nil() => apply_set(false)?,
            Some(v) if v.is_t() => apply_set(true)?,
            Some(v) if v.as_fixnum() == Some(0) => {
                apply_set(true)?;
                apply_set(false)?;
            }
            Some(_) => apply_set(false)?,
        }
    }

    let result = face_symbol;

    // Preserve GNU-visible live-frame font/default-parameter side effects,
    // but leave conversion to render-facing face attributes to redisplay.
    if args.len() >= 3 {
        let value = args[2];

        if let Ok(attr_name) = normalize_set_face_attribute_name(&args[1], symbol_mode) {
            let (canonical_attr, canonical_value) = normalize_face_attr_for_set_with_eval(
                Some(eval),
                resolved_face.is_canonical_named("default"),
                attr_name,
                value,
            )?;
            let mut public_effective_value = canonical_value;
            if canonical_attr == LFaceAttr::Font {
                let mut published_live_override = false;
                for (target, resolution) in opened_fonts {
                    let effective_value = resolution.font_value;
                    let changed =
                        set_realized_font_for_target(eval, target, resolved_face, effective_value)?;
                    if changed
                        && let FontFaceRealizationTarget::LiveFrame(live_frame_id) = target
                        && !changed_live_frames.contains(&live_frame_id)
                    {
                        changed_live_frames.push(live_frame_id);
                    }

                    // FACE_ATTR_STATE has one new-frame-default domain and one
                    // live-frame compatibility domain. Publish the selected
                    // frame first for FRAME=0; authoritative per-frame vectors
                    // above retain every distinct opened object and height.
                    let publish_override = target.defaults_frame() || !published_live_override;
                    if publish_override {
                        let defaults_frame = target.defaults_frame();
                        if effective_value != value {
                            set_face_override_id(
                                face_id,
                                canonical_attr,
                                effective_value,
                                defaults_frame,
                            );
                        }
                        for (derived_attr, derived_value) in
                            derived_face_attrs_from_font_value(&effective_value)
                        {
                            set_face_override_id(
                                face_id,
                                derived_attr,
                                derived_value,
                                defaults_frame,
                            );
                        }
                        if !defaults_frame {
                            published_live_override = true;
                        }
                        public_effective_value = effective_value;
                    }

                    if resolved_face.is_canonical_named("default")
                        && let FontFaceRealizationTarget::LiveFrame(frame_id) = target
                    {
                        // The `:font` value being set is the face's font.
                        super::font::install_default_face_frame_font(
                            eval,
                            frame_id,
                            &resolution,
                            super::font::DefaultFaceFont::Specified,
                        )?;
                    }
                }
            } else if resolved_face.is_canonical_named("default")
                && default_face_font_attr_affects_frame_font(canonical_attr)
            {
                // GNU handles FRAME=0 recursively, so each frame reopens the
                // font against its own display metrics after a family, height,
                // weight, slant, or width change.
                //
                // `set_font_frame_param` clears `default_face_done_p` before
                // `gui_set_font`'s `recompute_basic_faces` (src/xfaces.c:3974),
                // so that synchronous realization keeps the slot the caller
                // just set; the completion sets the flag again, and the next
                // redisplay realization forces the opened font's values
                // (which is how `:height 100` reads back as 100 until a
                // redisplay and as PIXEL_TO_POINT(14*10, 100) = 101 after it).
                for frame_id in changed_live_frames.iter().copied() {
                    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
                        frame.default_face_done = false;
                    }
                    sync_live_default_face_font_state(eval, frame_id)?;
                    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
                        frame.default_face_done = true;
                    }
                }
            }

            if resolved_face.is_canonical()
                && let Some(parameter) =
                    frame_parameter_for_face_attribute(&face_name, canonical_attr)
                && !face_value_is_relative_sentinel(canonical_value, symbol_mode)
            {
                for frame_id in changed_live_frames.iter().copied() {
                    publish_face_attribute_to_frame_parameter(
                        eval,
                        frame_id,
                        parameter,
                        public_effective_value,
                    )?;
                }
            }
        }
    }

    // GNU xfaces.c:3774-3780 marks only the live frames whose attribute
    // changed. FRAME=t mutates new-frame defaults and affects no live cache.
    realization::record_face_symbol_change(
        eval,
        resolved_face,
        realization::FaceChangeScope::Frames(&changed_live_frames),
    );

    Ok(result)
}

/// Convert a Lisp face attribute value to `FaceAttrValue` for `FaceTable`.
fn lisp_value_to_face_attr_resolved(
    attr: LFaceAttr,
    value: Value,
    resolver: FaceColorResolver<'_>,
) -> Option<crate::face::FaceAttrValue> {
    use crate::face::{
        FaceAttrValue, FontSlant, FontWeight, FontWidth, SpecifiedColor, Underline,
        UnderlinePosition, UnderlineStyle,
    };

    // GNU `UNSPECIFIEDP` is EQ against Qunspecified. A same-named symbol
    // is not that object, and it is not a color name.
    // This helper has no Context. `symbols-with-pos-enabled` is a dynamic
    // binding, so the compare stays bare. The setter stores the boot-time
    // sentinel; a style symbol inside a stored underline/box plist is also
    // compared bare here for the same reason.
    if face_value_is_sentinel(
        value,
        FaceSentinel::Unspecified,
        neovm_value::tagged::SymbolMode::Bare,
    ) {
        return Some(FaceAttrValue::Unspecified);
    }

    match attr {
        LFaceAttr::Foreground | LFaceAttr::Background | LFaceAttr::DistantForeground => {
            // CHECK_STRING runs after the three sentinel EQ tests
            // (src/xfaces.c:3561-3608). map_tty_color maps only STRINGP
            // (src/xfaces.c:6620-6648); tty_lookup_color returns false when
            // !STRINGP (src/xfaces.c:1088). Ignore and Reset stay the default
            // pixel. Any other symbol, including a fresh symbol named
            // "unspecified", is not a color.
            if classify_face_sentinel(value, neovm_value::tagged::SymbolMode::Bare).is_some() {
                return None;
            }
            let s = match value.kind() {
                ValueKind::Cons => value.cons_car().as_utf8_str(),
                _ => value.as_utf8_str(),
            };
            let s = s?;
            // Parse the lface string to a spec exactly once; realization —
            // the only spec-to-pixel bridge — happens here, at the boundary
            // where the runtime face table is built for a known frame class.
            let specification = SpecifiedColor::parse(s);
            let realized = resolver.realize(&specification);
            Some(FaceAttrValue::SpecifiedColor {
                specification,
                realized,
            })
        }
        LFaceAttr::Weight => {
            let name = value.as_bare_symbol_name()?;
            Some(FaceAttrValue::Weight(FontWeight::from_symbol(name)?))
        }
        LFaceAttr::Slant => {
            let name = value.as_bare_symbol_name()?;
            Some(FaceAttrValue::Slant(FontSlant::from_symbol(name)?))
        }
        LFaceAttr::Width => {
            let name = value.as_bare_symbol_name()?;
            Some(FaceAttrValue::Width(FontWidth::from_symbol(name)?))
        }
        LFaceAttr::Height => match height::BackendFaceHeight::try_from(value) {
            Ok(height) => Some(FaceAttrValue::Height(height.into())),
            Err(height::FaceHeightError::InvalidNumericHeight) => None,
            Err(height::FaceHeightError::BackendRange) => None,
        },
        LFaceAttr::Family | LFaceAttr::Foundry => {
            if value.is_string() {
                Some(FaceAttrValue::Text(value))
            } else {
                None
            }
        }
        LFaceAttr::Underline => {
            if value.is_nil() {
                return Some(FaceAttrValue::Bool(false));
            }
            if value.is_t() {
                return Some(FaceAttrValue::Bool(true));
            }
            if let Some(s) = value.as_utf8_str() {
                let specification = SpecifiedColor::parse(s);
                let color = resolver.realize(&specification);
                return Some(FaceAttrValue::SpecifiedUnderline {
                    underline: Underline {
                        style: UnderlineStyle::Line,
                        color,
                        position: UnderlinePosition::FontMetric,
                    },
                    color: Some(specification),
                });
            }
            // Plist form: (:style STYLE :color COLOR :position POS)
            if let Some(plist) = neovm_value::value::list_to_vec(&value) {
                let mut style = UnderlineStyle::Line;
                let mut color = None;
                let mut position = UnderlinePosition::FontMetric;
                let mut specification = None;
                let mut i = 0;
                while i + 1 < plist.len() {
                    let key = plist[i];
                    let val = &plist[i + 1];
                    // GNU realize_tty_face (xfaces.c:6770-6792) uses EQ for
                    // :style, :color, and the style / foreground-color symbols.
                    if face_id_eq_bare(key, style_kw_id()) {
                        style = eq_underline_style(*val, neovm_value::tagged::SymbolMode::Bare)
                            .unwrap_or(UnderlineStyle::Line);
                    } else if face_id_eq_bare(key, color_kw_id()) {
                        if face_id_eq_bare(*val, WellKnown::ForegroundColor.id()) {
                            // GNU xfaces.c:6771-6773 leaves the terminal
                            // underline slot at zero; this is not a color
                            // name and must never call tty-color-desc.
                            color = None;
                            specification = None;
                        } else if let Some(s) = val.as_utf8_str() {
                            let spec = SpecifiedColor::parse(s);
                            color = resolver.realize(&spec);
                            specification = Some(spec);
                        }
                    } else if face_id_eq_bare(key, position_kw_id()) {
                        position = UnderlinePosition::from_lisp(val);
                    }
                    i += 2;
                }
                return Some(FaceAttrValue::SpecifiedUnderline {
                    underline: Underline {
                        style,
                        color,
                        position,
                    },
                    color: specification,
                });
            }
            Some(FaceAttrValue::Bool(true))
        }
        LFaceAttr::Overline | LFaceAttr::StrikeThrough => {
            if value.is_nil() {
                return Some(FaceAttrValue::Bool(false));
            }
            if value.is_t() {
                return Some(FaceAttrValue::Bool(true));
            }
            if let Some(s) = value.as_utf8_str() {
                // GNU map_tty_color covers only fg/bg/underline; overline
                // and strike-through colors keep the non-TTY color lookup.
                let c = FaceColorResolver::Standard(resolver.platform())
                    .realize(&SpecifiedColor::parse(s))?;
                return Some(FaceAttrValue::Color(c));
            }
            Some(FaceAttrValue::Bool(value.is_truthy()))
        }
        LFaceAttr::Box => {
            // Single canonical GNU `:box` parser (`xfaces.c:2894-2905, 6388-6478`).
            // Box colors are not tty-mapped in GNU (`map_tty_color` covers only
            // fg/bg/underline). Explicit `:box nil` maps to `Bool(false)` so
            // `Face::set_attribute` records `FaceDecoration::Disabled` and
            // overrides an inherited box; invalid values (`0`, floats, unknown
            // symbols) return `None` instead of fabricating a box.
            match crate::face::parse_box_value_with_platform(&value, resolver.platform()) {
                crate::face::FaceDecoration::Enabled(border) => Some(FaceAttrValue::Box(border)),
                crate::face::FaceDecoration::Disabled => Some(FaceAttrValue::Bool(false)),
                crate::face::FaceDecoration::Unspecified => None,
            }
        }
        LFaceAttr::InverseVideo | LFaceAttr::Extend => Some(FaceAttrValue::Bool(value.is_truthy())),
        LFaceAttr::Inherit => {
            // Store raw face_ref. Matches GNU's `LFACE_INHERIT_INDEX`
            // slot which holds any face_ref (symbol / list / plist);
            // `merge_face_ref` dispatches on shape at resolution time.
            if value.is_nil() || value.is_bare_symbol_named("nil") {
                return Some(FaceAttrValue::Inherit(None));
            }
            Some(FaceAttrValue::Inherit(Some(value)))
        }
        LFaceAttr::Stipple => {
            // Store the raw stipple spec (a `(W H DATA)` cons, a bitmap file
            // string, or a symbol). GNU keeps it in `LFACE_STIPPLE_INDEX` and
            // realizes it to a pixmap at draw time; neomacs realizes it to a
            // `StipplePattern` in the layout bridge (`realize_face`).
            if value.is_nil() || value.is_bare_symbol_named("nil") {
                Some(FaceAttrValue::Stipple(None))
            } else {
                Some(FaceAttrValue::Stipple(Some(value)))
            }
        }
        LFaceAttr::Fontset => {
            if value.is_string() {
                Some(FaceAttrValue::Fontset(Some(value)))
            } else if face_value_is_sentinel(
                value,
                FaceSentinel::Reset,
                neovm_value::tagged::SymbolMode::Bare,
            ) || value.is_nil()
            {
                // GNU `merge_face_vectors` copies `reset` over inherited
                // values, and `face_fontset` treats non-string values as `-1`
                // (falling back to the default fontset).
                Some(FaceAttrValue::Fontset(Some(Value::symbol("reset"))))
            } else {
                None
            }
        }
        LFaceAttr::Font => None,
    }
}
#[doc(hidden)]
pub fn builtin_internal_get_lisp_face_attribute(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_min_args("internal-get-lisp-face-attribute", &args, 2)?;
    expect_max_args("internal-get-lisp-face-attribute", &args, 3)?;
    let defaults_frame = if let Some(frame) = args.get(2) {
        if frame.is_nil() {
            false
        } else if frame.is_t() {
            true
        } else if live_frame_designator_in_state(&eval.frame_manager(), frame) {
            false
        } else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), *frame],
            ));
        }
    } else {
        false
    };

    let face = resolve_face_name_for_domain(eval, &args[0], defaults_frame)?;
    // Keep the queried object. `Value::from_sym_id(intern(name))` would be the current
    // intern, and a miss would insert that other key into the eq table.
    let face_sym = face.symbol();
    let face_is_canonical = neovm_value::intern::is_canonical_id(face.0);
    let face_name = face.name().to_owned();
    let attr_name = normalize_face_attribute_name(&args[1], symbol_mode)?;

    if defaults_frame {
        let vector = if face_is_canonical {
            ensure_global_lisp_face_vector_by_symbol(eval, face)
        } else {
            lookup_face_new_frame_defaults_vector(eval, face_sym)
        };
        if let Some(vector) = vector
            && let Some(value) = lisp_face_vector_attr(vector, attr_name)
        {
            return Ok(present_stored_lisp_face_attribute(value, symbol_mode));
        }
        return Ok(present_stored_lisp_face_attribute(
            lisp_face_attribute_value_for_resolved(face, attr_name, true),
            symbol_mode,
        ));
    }

    let frame_id = match args.get(2) {
        None => Some(super::window_cmds::ensure_selected_frame_id(eval)),
        Some(v) if v.is_nil() => Some(super::window_cmds::ensure_selected_frame_id(eval)),
        Some(frame) if live_frame_designator_in_state(&eval.frame_manager(), frame) => {
            frame_id_from_designator(frame)
        }
        _ => None,
    };

    if face.is_canonical_named("default")
        && get_face_override_id(face.id(), attr_name, false).is_none()
        && matches!(
            attr_name,
            LFaceAttr::Font
                | LFaceAttr::Family
                | LFaceAttr::Foundry
                | LFaceAttr::Weight
                | LFaceAttr::Slant
                | LFaceAttr::Width
                | LFaceAttr::Height
        )
        && let Some(frame_id) = frame_id
        && let Some(fallback) = live_frame_font_attribute_fallback(eval, frame_id, attr_name)
    {
        return Ok(fallback);
    }

    let lisp_value = frame_id
        .and_then(|frame_id| {
            let initial = if face_is_canonical && is_known_lisp_face_name(&face_name) {
                FrameFaceInitial::SelectedBase
            } else {
                FrameFaceInitial::Empty
            };
            if face_is_canonical {
                ensure_frame_lisp_face_vector_by_symbol(
                    eval, frame_id, face_sym, &face_name, initial,
                )
            } else {
                lookup_frame_lisp_face_vector_by_symbol(eval, frame_id, face_sym)
            }
        })
        .and_then(|vector| lisp_face_vector_attr(vector, attr_name))
        .unwrap_or_else(|| lisp_face_attribute_value_for_resolved(face, attr_name, false));
    // GNU `internal-get-lisp-face-attribute` (xfaces.c:4230-4291) returns the
    // LISP face attribute (`LFACE_*` of `lface_from_face_name`), never the
    // *realized* face. Do NOT fall back to the runtime realized face here: the
    // realized face on this batch/mono frame still carries colors realized for
    // a color-capable display during the bootstrap image build (e.g. `error`
    // :foreground "#ff0000"), whereas GNU returns `unspecified` because no
    // display clause of the defface spec matched a mono terminal. The lisp face
    // value above (frame lisp vector slot, falling back to the base/override
    // value) is the GNU-faithful answer. A stored `:ignore-defface` is
    // presented as `unspecified` (`src/xfaces.c:4288-4289`).
    Ok(present_stored_lisp_face_attribute(lisp_value, symbol_mode))
}

/// `(internal-lisp-face-attribute-values ATTR)` -- return valid discrete values
/// for known boolean-like face attributes.
#[doc(hidden)]
pub fn builtin_internal_lisp_face_attribute_values(args: &[Value]) -> EvalResult {
    expect_args("internal-lisp-face-attribute-values", &args, 1)?;
    let attr_name = face_attr_value_name(&args[0])?;
    if LFaceAttr::from_keyword(resolve_sym(attr_name)).is_some_and(LFaceAttr::is_discrete_boolean) {
        Ok(Value::list(vec![Value::T, Value::NIL]))
    } else {
        Ok(Value::NIL)
    }
}

/// `(internal-lisp-face-equal-p FACE1 FACE2 &optional FRAME)` -- return t if
/// FACE1 and FACE2 resolve to equal face attributes in the selected frame or in
/// default face definitions when FRAME is t.
#[doc(hidden)]
pub fn builtin_internal_lisp_face_equal_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("internal-lisp-face-equal-p", &args, 2)?;
    expect_max_args("internal-lisp-face-equal-p", &args, 3)?;
    let defaults_frame = frame_defaults_flag(&eval.frame_manager(), args.get(2))?;
    let face1 = resolve_known_face_name_for_compare(eval, &args[0], defaults_frame)?;
    let face2 = resolve_known_face_name_for_compare(eval, &args[1], defaults_frame)?;
    for attr in LFACE_ATTRS {
        let v1 = lisp_face_attribute_value_for_resolved(face1, attr, defaults_frame);
        let v2 = lisp_face_attribute_value_for_resolved(face2, attr, defaults_frame);
        if v1 != v2 {
            return Ok(Value::NIL);
        }
    }
    Ok(Value::T)
}

/// Whether FACE_A and FACE_B have equal frame-local lface definitions.
///
/// This is GNU `Finternal_lisp_face_equal_p (A, B, FRAME, Qt)`, the predicate
/// `try_cursor_movement` uses to decide whether a point-only move may reuse the
/// window's glyph rows while line numbers are displayed (src/xdisp.c:19912-19918;
/// equality in src/xfaces.c:4516-4594). Every `LFACE_ATTRS` slot must match.
/// `inherit` additionally accepts exactly one level of direct, symbol-valued
/// `:inherit`: the inheriting face's other slots must be unspecified or equal
/// to the parent's. GNU deliberately ignores list-valued `:inherit` there.
///
/// Never signals. An unknown face, alias cycle, or malformed vector cannot be
/// proven equal and returns false.
pub(crate) fn lisp_faces_equal_in_frame(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    face_a: &str,
    face_b: &str,
    inherit: bool,
) -> bool {
    let Some((name_a, vector_a)) = resolved_lface_in_frame(eval, frame_id, face_a) else {
        return false;
    };
    let Some((name_b, vector_b)) = resolved_lface_in_frame(eval, frame_id, face_b) else {
        return false;
    };
    lface_vectors_equal(
        vector_a,
        vector_b,
        inherit.then_some((name_a, name_b)),
        eval.symbol_mode(),
    )
}

/// Resolve FACE_NAME through `face-alias` and return its lface vector.
///
/// Mirrors GNU `lface_from_face_name` (src/xfaces.c:2060-2100): the frame's
/// face hash first, then the global `face--new-frame-defaults` table. Returns
/// the canonical name beside the vector so the direct-`inherit` rule can
/// compare against the symbol the face actually names.
fn resolved_lface_in_frame(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    face_name: &str,
) -> Option<(Value, Value)> {
    let resolved = resolve_face_designator(
        eval,
        Value::from_sym_id(intern(face_name)),
        FaceAliasCyclePolicy::Signal,
    )
    .ok()?
    .name()?;
    let name = resolved.symbol();
    // Both tables store the lface vector as the hash value. A non-vector value
    // cannot be compared slot-wise and is not proven equal.
    let vector = lookup_frame_lisp_face_vector(eval, frame_id, resolved.name())
        .or_else(|| lookup_face_new_frame_defaults_vector(eval, name))?;
    if vector.as_vector_data().is_none() {
        return None;
    }
    Some((name, vector))
}

fn lface_vectors_equal(
    a: Value,
    b: Value,
    inherit_names: Option<(Value, Value)>,
    mode: neovm_value::tagged::SymbolMode,
) -> bool {
    let unspecified = unspecified_face_symbol();
    let slot =
        |vector: Value, attr: LFaceAttr| lisp_face_vector_attr(vector, attr).unwrap_or(unspecified);
    let other_attrs: Vec<LFaceAttr> = LFACE_ATTRS
        .iter()
        .copied()
        .filter(|attr| *attr != LFaceAttr::Inherit)
        .collect();
    // GNU compares every slot here, including `:inherit`; only the direct
    // inheritance tolerance below ignores that one slot.
    if LFACE_ATTRS
        .iter()
        .all(|attr| slot(a, *attr) == slot(b, *attr))
    {
        return true;
    }
    let Some((name_a, name_b)) = inherit_names else {
        return false;
    };
    // GNU accepts only a direct, symbol-valued `:inherit` edge. The inheriting
    // face may add no other attribute; inherited values are equal by identity
    // of the parent definition.
    let inherits = |child: Value, parent_name: Value, parent: Value| {
        slot(child, LFaceAttr::Inherit) == parent_name
            && other_attrs.iter().all(|attr| {
                let value = slot(child, *attr);
                face_value_is_sentinel(value, FaceSentinel::Unspecified, mode)
                    || value == slot(parent, *attr)
            })
    };
    inherits(a, name_b, b) || inherits(b, name_a, a)
}

/// `(internal-lisp-face-empty-p FACE &optional FRAME)` -- return t if FACE has
/// only unspecified attributes in selected/default face definitions.
#[doc(hidden)]
pub fn builtin_internal_lisp_face_empty_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_min_args("internal-lisp-face-empty-p", &args, 1)?;
    expect_max_args("internal-lisp-face-empty-p", &args, 2)?;
    let defaults_frame = frame_defaults_flag(&eval.frame_manager(), args.get(1))?;
    let face = resolve_known_face_name_for_compare(eval, &args[0], defaults_frame)?;
    for attr in LFACE_ATTRS {
        let v = lisp_face_attribute_value_for_resolved(face, attr, defaults_frame);
        if !face_value_is_sentinel(v, FaceSentinel::Unspecified, symbol_mode) {
            return Ok(Value::NIL);
        }
    }
    Ok(Value::T)
}

/// Explicit post-merge cache synchronization strategy for
/// `internal-merge-in-global-face`.
///
/// Modeling the post-merge action as a closed enum prevents a frame-wide
/// `FaceChangeScope::Frames` invalidation from running ahead of
/// `realize_default_after_global_merge` on a TTY frame (GNU `xfaces.c:4353-4412`
/// refreshes only an existing cached default face without flushing unrelated
/// cached faces unless global string colors update frame parameters).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobalFaceMergeAction {
    TermcapCachedDefault,
    WindowSystemDefault,
    RecordFrameInvalidation,
    RecordDefinitionsOnly,
}

impl GlobalFaceMergeAction {
    fn select(
        is_default: bool,
        frame_class: Option<FrameFaceClass>,
        realization_enabled: bool,
        local_existed: bool,
    ) -> Self {
        match (is_default, frame_class) {
            (true, Some(FrameFaceClass::Termcap)) if realization_enabled => {
                Self::TermcapCachedDefault
            }
            (true, Some(FrameFaceClass::WindowSystem)) => Self::WindowSystemDefault,
            (false, _) if realization_enabled && local_existed => Self::RecordDefinitionsOnly,
            _ => Self::RecordFrameInvalidation,
        }
    }
}

#[doc(hidden)]
pub fn builtin_internal_merge_in_global_face(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args("internal-merge-in-global-face", &args, 2)?;
    if !live_frame_designator_in_state(&eval.frame_manager(), &args[1]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), args[1]],
        ));
    }
    let face = resolve_face_name_for_merge(eval, &args[0])?;
    let face_name = face.name();
    if !(face.is_canonical() && is_known_lisp_face_name(face_name)) {
        mark_created_lisp_face_id(face.id(), face_name);
        mark_selected_created_lisp_face_id(face.id());
    }
    merge_defaults_overrides_into_selected_id(face.id(), symbol_mode);
    let frame_id = frame_id_from_designator(&args[1])
        .expect("validated frame designator should decode to frame id");
    let local_existed =
        lookup_frame_lisp_face_vector_by_symbol(eval, frame_id, face.symbol()).is_some();
    if let (Some(global_vector), Some(local_vector)) = (
        ensure_global_lisp_face_vector_by_symbol(eval, face),
        ensure_frame_lisp_face_vector_by_symbol(
            eval,
            frame_id,
            face.symbol(),
            face_name,
            FrameFaceInitial::Empty,
        ),
    ) {
        let mut global_explicit_font: Option<Value> = None;
        let mut global_derived_font_attr = false;
        for attr in LFACE_ATTRS {
            let Some(global_value) = lisp_face_vector_attr(global_vector, attr) else {
                continue;
            };
            // GNU xfaces.c:4339-4343. `IGNORE_DEFFACE_P` / `UNSPECIFIEDP` are
            // `EQ` against the boot-time seeds, not names. An `:ignore-defface`
            // slot resets the local attribute to `unspecified` without naming a
            // new frame font.
            let sentinel = classify_face_sentinel(global_value, symbol_mode);
            if !matches!(
                sentinel,
                Some(FaceSentinel::Unspecified | FaceSentinel::IgnoreDefface)
            ) && default_face_font_attr_affects_frame_font(attr)
            {
                if attr == LFaceAttr::Font {
                    global_explicit_font = Some(global_value);
                } else {
                    global_derived_font_attr = true;
                }
            }
            match sentinel {
                Some(FaceSentinel::IgnoreDefface) => {
                    set_lisp_face_vector_attr(local_vector, attr, unspecified_face_symbol());
                }
                Some(FaceSentinel::Unspecified) => {}
                Some(FaceSentinel::Reset) | None => {
                    set_lisp_face_vector_attr(local_vector, attr, global_value);
                }
            }
        }
        let global_font_source = if global_derived_font_attr {
            Some(super::font::GlobalMergeFontSource::DerivedAttributes)
        } else {
            global_explicit_font.map(super::font::GlobalMergeFontSource::ExplicitFont)
        };
        sync_face_overrides_from_lisp_face_vector_id(face.id(), local_vector, false, symbol_mode);
        let affected = [frame_id];
        let action = GlobalFaceMergeAction::select(
            face.is_canonical_named("default"),
            eval.frame_face_class(frame_id),
            crate::face::realization::enabled(),
            local_existed,
        );
        match action {
            GlobalFaceMergeAction::TermcapCachedDefault => {
                // GNU xfaces.c:4353-4412 refreshes only an existing cached
                // default face immediately without purging unrelated cached
                // faces (unless global string colors trigger
                // `modify-frame-parameters`).
                realization::realize_default_after_global_merge(
                    eval,
                    frame_id,
                    global_vector,
                    local_vector,
                )?;
            }
            GlobalFaceMergeAction::WindowSystemDefault => {
                let scope = realization::FaceChangeScope::Frames(&affected);
                // Invalidate face realizations BEFORE running Lisp callbacks
                // inside font synchronization / `frame-set-background-mode` so
                // any re-entrant `redisplay` observes the merged face
                // definition rather than stale cached faces.
                realization::record_face_symbol_change(eval, face, scope);
                let default_face_done = eval
                    .frame_manager()
                    .get(frame_id)
                    .is_some_and(|frame| frame.default_face_done);
                if default_face_done && let Some(font_source) = global_font_source {
                    super::font::sync_live_default_face_font_after_global_merge(
                        eval,
                        frame_id,
                        font_source,
                    )?;
                }
                realization::publish_default_face_colors(eval, frame_id, global_vector)?;
                realization::record_face_symbol_change(eval, face, scope);
            }
            GlobalFaceMergeAction::RecordDefinitionsOnly => {
                // GNU xfaces.c:4336-4351 merges existing nondefault definitions
                // without freeing realizations. New demands must still read the
                // new lface.
                realization::record_face_symbol_change(
                    eval,
                    face,
                    realization::FaceChangeScope::DefinitionsOnly(&affected),
                );
            }
            GlobalFaceMergeAction::RecordFrameInvalidation => {
                realization::record_face_symbol_change(
                    eval,
                    face,
                    realization::FaceChangeScope::Frames(&affected),
                );
            }
        }
        return Ok(Value::NIL);
    }

    let affected = [frame_id];
    let scope = if crate::face::realization::enabled()
        && local_existed
        && !face.is_canonical_named("default")
    {
        realization::FaceChangeScope::DefinitionsOnly(&affected)
    } else {
        realization::FaceChangeScope::Frames(&affected)
    };
    realization::record_face_symbol_change(eval, face, scope);
    Ok(Value::NIL)
}

/// `(face-attribute-relative-p ATTRIBUTE VALUE)` -- return t if VALUE is a
/// relative form for ATTRIBUTE.
#[inline]
pub fn face_attribute_relative_p(
    attribute: Value,
    value: Value,
    mode: neovm_value::tagged::SymbolMode,
) -> Value {
    // GNU xfaces.c:4206 is `EQ (value, Qunspecified) || EQ (value, QCignore_defface)`.
    // A symbol named `ignore-defface` without the colon is not that object.
    if face_value_is_relative_sentinel(value, mode) {
        return Value::T;
    }

    // GNU xfaces.c:4208 is `EQ (attribute, QCheight)` only.
    let height_attr = face_id_eq(attribute, lface_keyword_id(LFaceAttr::Height), mode);
    if !height_attr {
        return Value::NIL;
    }

    Value::bool_val(!(value.is_fixnum() || value.as_char().is_some()))
}

/// `(merge-face-attribute ATTRIBUTE VALUE1 VALUE2)` -- return VALUE1 unless it
/// is the symbol `unspecified`, in which case return VALUE2.
#[inline]
pub fn merge_face_attribute(
    eval: Option<&mut neovm_eval::emacs_core::eval::Context>,
    attribute: Value,
    value1: Value,
    value2: Value,
) -> Value {
    let mode = eval
        .as_deref()
        .map(|ctx| ctx.symbol_mode())
        .unwrap_or(neovm_value::tagged::SymbolMode::Bare);
    // GNU xfaces.c:4221. Same two EQ tests as `face-attribute-relative-p`.
    if face_value_is_relative_sentinel(value1, mode) {
        return value2;
    }

    let height_attr = face_id_eq(attribute, lface_keyword_id(LFaceAttr::Height), mode);
    if height_attr {
        return merge_face_height_value(eval, value1, value2, value1);
    }

    value1
}

/// `(face-list &optional FRAME)` -- return list of known face names.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_face_list(args: &[Value]) -> EvalResult {
    expect_max_args("face-list", &args, 1)?;
    Ok(Value::list(
        all_defined_face_names_sorted_by_id_desc()
            .iter()
            .map(|name| Value::from_sym_id(intern(name)))
            .collect(),
    ))
}

fn expect_color_string(value: &Value) -> Result<String, Flow> {
    match value.kind() {
        ValueKind::String => Ok(font_string_text(value).expect("checked string")),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
    }
}

fn expect_optional_color_frame_arg(args: &[Value], idx: usize) -> Result<(), Flow> {
    if let Some(frame) = args.get(idx)
        && !frame.is_nil()
        && !frame.is_frame()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("framep"), *frame],
        ));
    }
    Ok(())
}

fn selected_or_designated_live_frame_id(
    frames: &FrameManager,
    frame: Option<&Value>,
) -> Result<FrameId, Flow> {
    match frame {
        None => frames
            .selected_frame()
            .map(|frame| frame.id)
            .ok_or_else(|| signal("error", vec![Value::string("No selected frame")])),
        Some(v) if v.is_nil() => frames
            .selected_frame()
            .map(|frame| frame.id)
            .ok_or_else(|| signal("error", vec![Value::string("No selected frame")])),
        Some(value) if live_frame_designator_in_state(frames, value) => {
            Ok(frame_id_from_designator(value)
                .expect("live frame designator should decode to frame id"))
        }
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *other],
        )),
    }
}

fn graphic_color_target_frame_id(
    ctx: &neovm_eval::emacs_core::eval::Context,
    frame: Option<&Value>,
) -> Result<Option<FrameId>, Flow> {
    let frame_id = selected_or_designated_live_frame_id(&ctx.frame_manager(), frame)?;
    Ok(ctx
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.effective_window_system())
        .filter(|window_system| super::display::gui_window_system_active_value(*window_system))
        .map(|_| frame_id))
}

fn parse_color_16bit_any(
    color_name: &str,
    platform: &neomacs_display_protocol::PlatformColorMap,
) -> Option<(i64, i64, i64)> {
    platform
        .resolve_16bit(color_name)
        .map(|(r, g, b)| (i64::from(r), i64::from(g), i64::from(b)))
}

/// `(color-defined-p COLOR &optional FRAME)` -- nil if unknown; otherwise truthy
/// for known RGB/hex and supported terminal color names.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_color_defined_p(args: &[Value]) -> EvalResult {
    expect_min_args("color-defined-p", &args, 1)?;
    expect_max_args("color-defined-p", &args, 2)?;
    expect_optional_color_device_arg(&args, 1)?;
    match args[0].kind() {
        ValueKind::String => Ok(Value::bool_val(!builtin_color_values(&[args[0]])?.is_nil())),
        _ => Ok(Value::NIL),
    }
}

#[doc(hidden)]
pub fn builtin_xw_color_defined_p_ctx(
    ctx: &neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("xw-color-defined-p", &args, 1)?;
    expect_max_args("xw-color-defined-p", &args, 2)?;
    if graphic_color_target_frame_id(ctx, args.get(1))?.is_none() {
        // GNU `Fxw_color_defined_p` (`src/xfns.c:5587`) calls
        // `decode_window_system_frame` -> `check_window_system` before
        // `CHECK_STRING`.
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    }
    let color_name = match args[0].kind() {
        ValueKind::String => font_string_text(&args[0]).expect("checked string"),
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), args[0]],
            ));
        }
    };
    Ok(Value::bool_val(
        resolve_color_16bit_for_ctx(ctx, &color_name).is_some(),
    ))
}

/// Walk the live Lisp `w32-color-map` alist (`((NAME . COLORREF) ...)`)
/// case-insensitively, matching GNU `w32_color_map_lookup`
/// (`src/w32fns.c:852-879`, **UNATTESTED** against a Windows GNU Emacs 31.1
/// binary). Uses Floyd cycle detection so a circular user list terminates.
fn lookup_live_w32_color_map_rgb8(map_val: Value, name: &str) -> Option<(u8, u8, u8)> {
    let mut cursor = map_val;
    let mut slow = map_val;
    let mut advance_slow = false;
    while cursor.is_cons() {
        let elt = cursor.cons_car();
        if elt.is_cons()
            && let Some(key) = elt.cons_car().as_lisp_string()
            && key.as_bytes().eq_ignore_ascii_case(name.as_bytes())
            && let Some(colorref) = elt.cons_cdr().as_fixnum()
        {
            let r = (colorref & 0xff) as u8;
            let g = ((colorref >> 8) & 0xff) as u8;
            let b = ((colorref >> 16) & 0xff) as u8;
            return Some((r, g, b));
        }
        cursor = cursor.cons_cdr();
        if advance_slow && slow.is_cons() {
            slow = slow.cons_cdr();
            if cursor == slow {
                break;
            }
        }
        advance_slow = !advance_slow;
    }
    None
}

/// Resolve a color on Win32 using GNU `x_to_w32_color` / `w32_color_map_lookup`
/// (`src/w32fns.c:852-879, 931-973`, **UNATTESTED** against a Windows GNU Emacs
/// 31.1 binary): strict lowercase `parse_color_spec` truncated to 8-bit, then
/// live `w32-color-map` lookup (with trailing ASCII digit stripping fallback)
/// when `w32-color-map` is bound, falling back to `PlatformColorMap` only when
/// `w32-color-map` is unbound (e.g. unit tests without `x-open-connection`).
pub(crate) fn resolve_w32_color_16bit_live(
    ctx: &neovm_eval::emacs_core::eval::Context,
    color_name: &str,
) -> Option<(i64, i64, i64)> {
    let expand_8bit =
        |(r, g, b): (u8, u8, u8)| (i64::from(r) * 257, i64::from(g) * 257, i64::from(b) * 257);
    if let Some((r, g, b)) = neomacs_display_protocol::x11_color_spec_16bit(color_name.as_bytes()) {
        return Some(expand_8bit((
            (r >> 8) as u8,
            (g >> 8) as u8,
            (b >> 8) as u8,
        )));
    }
    if let Some(map_val) = ctx.variable_value_in_buffer(
        ctx.buffer_manager().current_buffer(),
        intern("w32-color-map"),
    ) {
        if let Some(rgb8) = lookup_live_w32_color_map_rgb8(map_val, color_name) {
            return Some(expand_8bit(rgb8));
        }
        let bytes = color_name.as_bytes();
        if let Some(&last) = bytes.last()
            && last.is_ascii_digit()
        {
            let mut end = bytes.len();
            while end > 1 && bytes[end - 1].is_ascii_digit() {
                end -= 1;
            }
            if let Some(approx) = color_name.get(..end)
                && let Some(rgb8) = lookup_live_w32_color_map_rgb8(map_val, approx)
            {
                return Some(expand_8bit(rgb8));
            }
        }
        return None;
    }
    parse_color_16bit_any(color_name, ctx.platform_colors())
}

fn resolve_color_16bit_for_ctx(
    ctx: &neovm_eval::emacs_core::eval::Context,
    color_name: &str,
) -> Option<(i64, i64, i64)> {
    if ctx.platform_colors().is_win32() {
        resolve_w32_color_16bit_live(ctx, color_name)
    } else {
        parse_color_16bit_any(color_name, ctx.platform_colors())
    }
}

/// Resolve a color through GNU's `FRAME_TERMINAL(f)->defined_color_hook`
/// (`color-distance`, `src/xfaces.c:4809`, `alloc = false`; `color-gray-p`,
/// `src/xfaces.c:1214`). On macOS (`Ns`), mirrors `ns_query_color` truncation
/// (`src/nsterm.m:2324-2326`) rather than `Fxw_color_values` `lrint` rounding
/// (`src/nsfns.m:2642-2643`).
fn resolve_defined_color_16bit_for_ctx(
    ctx: &neovm_eval::emacs_core::eval::Context,
    color_name: &str,
) -> Option<(i64, i64, i64)> {
    if ctx.platform_colors().is_win32() {
        resolve_w32_color_16bit_live(ctx, color_name)
    } else {
        ctx.platform_colors()
            .resolve_defined_16bit(color_name)
            .map(|(r, g, b)| (i64::from(r), i64::from(g), i64::from(b)))
    }
}

/// `(color-values COLOR &optional FRAME)` -- resolve COLOR and return a
/// terminal-compatible `(R G B)` list with 16-bit component values.
///
/// In batch/TTY compatibility mode we approximate resolved colors to the
/// nearest entry in the 8-color terminal palette.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_color_values(args: &[Value]) -> EvalResult {
    expect_min_args("color-values", &args, 1)?;
    expect_max_args("color-values", &args, 2)?;
    expect_optional_color_device_arg(&args, 1)?;
    let color_name = match args[0].kind() {
        ValueKind::String => font_string_text(&args[0]).expect("checked string"),
        _ => return Ok(Value::NIL),
    };
    let lower = color_name.trim().to_lowercase();
    let resolved = parse_color_spec(lower.as_bytes()).or_else(|| parse_named_color_16bit(&lower));
    let Some((r, g, b)) = resolved.map(approximate_tty_color) else {
        return Ok(Value::NIL);
    };
    Ok(Value::list(vec![
        Value::fixnum(r),
        Value::fixnum(g),
        Value::fixnum(b),
    ]))
}

#[doc(hidden)]
pub fn builtin_xw_color_values_ctx(
    ctx: &neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("xw-color-values", &args, 1)?;
    expect_max_args("xw-color-values", &args, 2)?;
    if graphic_color_target_frame_id(ctx, args.get(1))?.is_none() {
        // GNU `Fxw_color_values` (`src/xfns.c:5603`) calls
        // `decode_window_system_frame` -> `check_window_system` before
        // `CHECK_STRING`.
        return Err(signal(
            "error",
            vec![Value::string("Window system frame should be used")],
        ));
    }
    let color_name = match args[0].kind() {
        ValueKind::String => font_string_text(&args[0]).expect("checked string"),
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), args[0]],
            ));
        }
    };
    let Some((r, g, b)) = resolve_color_16bit_for_ctx(ctx, &color_name) else {
        return Ok(Value::NIL);
    };
    Ok(Value::list(vec![
        Value::fixnum(r),
        Value::fixnum(g),
        Value::fixnum(b),
    ]))
}

/// `(color-values-from-color-spec COLOR-SPEC)` -- parse hex color spec and
/// return raw `(R G B)` 16-bit channel values.
#[doc(hidden)]
pub fn builtin_color_values_from_color_spec(args: &[Value]) -> EvalResult {
    expect_args("color-values-from-color-spec", &args, 1)?;
    let color_spec = expect_color_string(&args[0])?;
    let Some((r, g, b)) = parse_color_spec(color_spec.as_bytes()) else {
        return Ok(Value::NIL);
    };
    Ok(Value::list(vec![
        Value::fixnum(r),
        Value::fixnum(g),
        Value::fixnum(b),
    ]))
}

/// `(color-gray-p COLOR &optional FRAME)` -- t if COLOR resolves to equal RGB
/// channels, nil otherwise.
#[doc(hidden)]
pub fn builtin_color_gray_p(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("color-gray-p", &args, 1)?;
    expect_max_args("color-gray-p", &args, 2)?;
    let _ = expect_color_string(&args[0])?;
    expect_optional_color_frame_arg(&args, 1)?;
    // GNU `Fcolor_gray_p` -> `face_color_gray_p` (xfaces.c:1214-1235) resolves
    // the name through the frame's colour hook -- the same `tty-color-desc'
    // path as `color-values'/`color-distance', not a private name table -- and
    // treats an unresolvable colour as simply "not gray" (false), never an
    // error.
    let graphic = graphic_color_target_frame_id(ctx, args.get(1))
        .map(|id| id.is_some())
        .unwrap_or(false);
    let Ok((r, g, b)) = resolve_color_distance_rgb(ctx, &args[0], graphic) else {
        return Ok(Value::NIL);
    };
    Ok(Value::bool_val(color_is_gray(r, g, b)))
}

/// GNU `face_color_gray_p` (xfaces.c:1214-1235): a colour is "gray" if it is
/// close to black (every 16-bit channel < 5000) or its channels are within 5%
/// (`max/20`) of one another.
fn color_is_gray(r: i64, g: i64, b: i64) -> bool {
    if r < 5000 && g < 5000 && b < 5000 {
        return true;
    }
    (r - g).abs() < r.max(g) / 20 && (g - b).abs() < g.max(b) / 20 && (b - r).abs() < b.max(r) / 20
}

/// `(color-supported-p COLOR &optional FRAME BACKGROUND-P)` -- t if COLOR
/// can be displayed on FRAME, mirroring GNU `Fcolor_supported_p` ->
/// `face_color_supported_p` (`src/xfaces.c:1277-1290`).
#[doc(hidden)]
pub fn builtin_color_supported_p(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("color-supported-p", &args, 1)?;
    expect_max_args("color-supported-p", &args, 3)?;
    let _ = expect_color_string(&args[0])?;
    expect_optional_color_frame_arg(&args, 1)?;
    let _ = args.get(2);
    let graphic = graphic_color_target_frame_id(ctx, args.get(1))
        .map(|id| id.is_some())
        .unwrap_or(false);
    Ok(Value::bool_val(
        resolve_color_distance_rgb(ctx, &args[0], graphic).is_ok(),
    ))
}

fn expect_optional_color_distance_frame_arg(
    frames: &FrameManager,
    args: &[Value],
    idx: usize,
) -> Result<(), Flow> {
    if let Some(frame) = args.get(idx)
        && !frame.is_nil()
        && !live_frame_designator_in_state(frames, frame)
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *frame],
        ));
    }
    Ok(())
}

fn invalid_color_error(value: &Value) -> Flow {
    neovm_value::error::signal_error_with_arg("Invalid color", *value)
}

/// Parse an `(R G B)` list of fixnums, mirroring GNU `parse_rgb_list`
/// (`src/xfaces.c`). Returns None unless the value is a 3+ element list whose
/// first three elements are fixnums.
fn parse_rgb_list(value: &Value) -> Option<(i64, i64, i64)> {
    let items = list_to_vec(value)?;
    if items.len() < 3 {
        return None;
    }
    Some((
        items[0].as_fixnum()?,
        items[1].as_fixnum()?,
        items[2].as_fixnum()?,
    ))
}

/// Resolve a `color-distance` argument to a 16-bit `(R G B)` triple, mirroring
/// GNU `Fcolor_distance` (`src/xfaces.c:4792`): an `(R G B)` list parses
/// directly via `parse_rgb_list`; a string is resolved through the frame
/// terminal's `defined_color_hook`. On a graphic frame that hook parses the
/// raw RGB; on a TTY frame (`tty_defined_color`) it calls `tty_lookup_color`,
/// which dispatches to the Lisp `tty-color-desc` to find the nearest entry in
/// the active terminal palette. We reproduce that TTY path so batch results
/// match GNU (e.g. "#808080" and "#c0c0c0" both quantize to white).
fn resolve_color_distance_rgb(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    value: &Value,
    graphic: bool,
) -> Result<(i64, i64, i64), Flow> {
    if let Some(rgb) = parse_rgb_list(value) {
        return Ok(rgb);
    }
    if !value.is_string() {
        return Err(invalid_color_error(value));
    }
    let color = font_string_text(value).expect("checked string");
    if graphic {
        return resolve_defined_color_16bit_for_ctx(ctx, &color)
            .ok_or_else(|| invalid_color_error(value));
    }
    // GNU `tty_defined_color` (`src/xfaces.c:1147-1174`) initializes
    // `status = true`, `pixel = FACE_TTY_DEFAULT_COLOR`, and RGB `(0, 0, 0)`,
    // and skips `tty_lookup_color` when `*color_name == '\0'`.
    if let Some(default @ TtyDefaultColor::Empty) = TtyDefaultColor::from_name(&color) {
        return Ok(default.rgb());
    }
    // TTY frame: resolve via `tty-color-desc' -> (NAME INDEX R G B), exactly as
    // GNU's `tty_lookup_color' does. GNU guards this with `Ffboundp
    // (Qtty_color_desc)' and treats a failed lookup as "not resolved" (false),
    // never an error; mirror that so a bare environment (e.g. unit tests
    // without term/tty-colors.el loaded, where the call may signal) falls back
    // to a coarse quantization instead of propagating the signal.
    if ctx.obarray().fboundp("tty-color-desc")
        && let Ok(desc) = ctx.funcall_general(Value::symbol("tty-color-desc"), vec![*value])
        && let Some(items) = list_to_vec(&desc)
        && items.len() >= 5
        && let (Some(r), Some(g), Some(b)) = (
            items[2].as_fixnum(),
            items[3].as_fixnum(),
            items[4].as_fixnum(),
        )
    {
        return Ok((r, g, b));
    }
    // GNU consults the terminal-default sentinels only AFTER the palette
    // lookup has failed to resolve a pixel (src/xfaces.c:1160-1167), so the
    // order here matters: a palette entry named `unspecified-bg' would win.
    if let Some(default) = TtyDefaultColor::from_name(&color) {
        return Ok(default.rgb());
    }
    parse_color_16bit_any(&color, ctx.platform_colors())
        .map(approximate_tty_color)
        .ok_or_else(|| invalid_color_error(value))
}

/// The three colour names that resolve to TTY default sentinels with RGB
/// `(0, 0, 0)` in GNU `tty_defined_color` (`src/xfaces.c:1143-1174`):
/// - `""` (or leading NUL): skips `if (*color_name)` so `status` stays `true`
///   and `pixel` stays `FACE_TTY_DEFAULT_COLOR`.
/// - `"unspecified-fg"` -> `FACE_TTY_DEFAULT_FG_COLOR` (only if `tty-color-desc`
///   did not resolve it).
/// - `"unspecified-bg"` -> `FACE_TTY_DEFAULT_BG_COLOR` (only if `tty-color-desc`
///   did not resolve it).
///
/// This is deliberately NOT wired into `tty-color-alist' or the Lisp
/// `color-values'/`color-defined-p', which answer nil for these names in GNU
/// too: the sentinel branch exists only in the C `defined_color_hook'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TtyDefaultColor {
    /// Empty C string (`*color_name == '\0'`) -> `FACE_TTY_DEFAULT_COLOR`.
    Empty,
    /// `unspecified-fg' -> `FACE_TTY_DEFAULT_FG_COLOR'.
    Foreground,
    /// `unspecified-bg' -> `FACE_TTY_DEFAULT_BG_COLOR'.
    Background,
}

impl TtyDefaultColor {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        if name.is_empty() || name.starts_with('\0') {
            return Some(Self::Empty);
        }
        match name {
            "unspecified-fg" => Some(Self::Foreground),
            "unspecified-bg" => Some(Self::Background),
            _ => None,
        }
    }

    /// GNU's zero defaults, left untouched by the sentinel branch
    /// (src/xfaces.c:1151-1153).  Both sentinels therefore carry the same
    /// colour value, so the distance between them is zero.
    pub(crate) fn rgb(self) -> (i64, i64, i64) {
        (0, 0, 0)
    }
}

fn color_distance_metric(lhs: (i64, i64, i64), rhs: (i64, i64, i64)) -> i64 {
    // GNU `color_distance` (xfaces.c): the Riemersma colour metric over 16-bit
    // channels (the inputs here are already 0..65535). This is a more even
    // approximation of L*u*v* than the 8-bit redmean variant.
    // See https://www.compuphase.com/cmetric.htm
    let r = lhs.0 - rhs.0;
    let g = lhs.1 - rhs.1;
    let b = lhs.2 - rhs.2;
    let r_mean = (lhs.0 + rhs.0) >> 1;
    ((((2 * 65536 + r_mean) * r * r) >> 16)
        + 4 * g * g
        + (((2 * 65536 + 65535 - r_mean) * b * b) >> 16))
        >> 16
}

/// `(color-distance COLOR1 COLOR2 &optional FRAME METRIC)` -- return a
/// perceptual distance between colors. Mirrors GNU `Fcolor_distance`.
#[doc(hidden)]
pub fn builtin_color_distance(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("color-distance", &args, 2)?;
    expect_max_args("color-distance", &args, 4)?;
    expect_optional_color_distance_frame_arg(&ctx.frame_manager(), &args, 2)?;
    // GNU resolves the frame's terminal type (graphic vs TTY) to pick the
    // colour-definition hook. When no frame is available (e.g. a bare
    // headless context), default to the TTY path, which is also the
    // batch/`--batch' default.
    let graphic = graphic_color_target_frame_id(ctx, args.get(2))
        .map(|id| id.is_some())
        .unwrap_or(false);
    let lhs = resolve_color_distance_rgb(ctx, &args[0], graphic)?;
    let rhs = resolve_color_distance_rgb(ctx, &args[1], graphic)?;
    if let Some(metric) = args.get(3).filter(|m| !m.is_nil()) {
        // GNU calls METRIC with two (RED GREEN BLUE) lists.
        let metric = *metric;
        return ctx.funcall_general(
            metric,
            vec![
                Value::list(vec![
                    Value::fixnum(lhs.0),
                    Value::fixnum(lhs.1),
                    Value::fixnum(lhs.2),
                ]),
                Value::list(vec![
                    Value::fixnum(rhs.0),
                    Value::fixnum(rhs.1),
                    Value::fixnum(rhs.2),
                ]),
            ],
        );
    }
    Ok(Value::fixnum(color_distance_metric(lhs, rhs)))
}

/// GNU `parse_color_spec` (src/xfaces.c:976-1043), answering the `i64` channels
/// the builtins below report.
///
/// The parser itself is shared with the renderer
/// ([`neomacs_display_protocol::x11_color_spec_16bit`]), so `color-values` and
/// the XPM decoder's values cannot drift apart; this wrapper only widens the
/// channels.
fn parse_color_spec(spec: &[u8]) -> Option<(i64, i64, i64)> {
    neomacs_display_protocol::x11_color_spec_16bit(spec)
        .map(|(red, green, blue)| (i64::from(red), i64::from(green), i64::from(blue)))
}

fn parse_named_color_16bit(name: &str) -> Option<(i64, i64, i64)> {
    let color = crate::face::Color::from_name(name)?;
    Some((
        i64::from(color.r) * 257,
        i64::from(color.g) * 257,
        i64::from(color.b) * 257,
    ))
}

fn approximate_tty_color((r, g, b): (i64, i64, i64)) -> (i64, i64, i64) {
    // Emacs batch/TTY behavior is effectively a coarse 8-color quantization.
    // A narrow channel spread is treated as gray, otherwise channels are
    // quantized relative to the local min/max midpoint.
    const GRAY_BAND: i64 = 0x1111;
    const BRIGHT_THRESHOLD: i64 = 0x8888;

    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max - min <= GRAY_BAND {
        return if max >= BRIGHT_THRESHOLD {
            (65535, 65535, 65535)
        } else {
            (0, 0, 0)
        };
    }

    let mid = (max + min) / 2;
    (
        if r >= mid { 65535 } else { 0 },
        if g >= mid { 65535 } else { 0 },
        if b >= mid { 65535 } else { 0 },
    )
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn invalid_get_device_terminal_error(value: &Value) -> Flow {
    signal(
        "error",
        vec![Value::string(format!(
            "Invalid argument {} in 'get-device-terminal'",
            neovm_eval::emacs_core::print::print_value(value)
        ))],
    )
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn color_device_designator_p(value: &Value) -> bool {
    match value.kind() {
        ValueKind::Nil => true,
        _ => frame_device_designator_p(value),
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn expect_optional_color_device_arg(args: &[Value], idx: usize) -> Result<(), Flow> {
    if let Some(value) = args.get(idx)
        && !color_device_designator_p(value)
    {
        return Err(invalid_get_device_terminal_error(value));
    }
    Ok(())
}

/// `(defined-colors &optional FRAME)` -- return a list of defined color names.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_defined_colors(args: &[Value]) -> EvalResult {
    expect_max_args("defined-colors", &args, 1)?;
    expect_optional_color_device_arg(&args, 0)?;
    let colors = vec![
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    ];
    Ok(Value::list(colors.into_iter().map(Value::string).collect()))
}

/// `(face-id FACE &optional FRAME)` -- return numeric face id for known and
/// dynamically created faces.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_face_id(args: &[Value]) -> EvalResult {
    expect_min_args("face-id", &args, 1)?;
    expect_max_args("face-id", &args, 2)?;
    if args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        ));
    }

    if let Some(name) = symbol_name_for_face_value(&args[0]) {
        if let Some(id) = face_id_for_name(&name) {
            return Ok(Value::fixnum(id));
        }
        if is_created_lisp_face(&name) {
            ensure_dynamic_face_id(&name);
            if let Some(id) = face_id_for_name(&name) {
                return Ok(Value::fixnum(id));
            }
        }
    }
    let rendered = neovm_eval::emacs_core::print::print_value(&args[0]);
    Err(signal(
        "error",
        vec![Value::string(format!("Not a face: {rendered}"))],
    ))
}

#[doc(hidden)]
pub fn builtin_face_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_min_args("face-font", &args, 1)?;
    expect_max_args("face-font", &args, 3)?;

    let defaults_frame = args.get(1).is_some_and(|v| v.is_t());
    if defaults_frame {
        let face_name = resolve_face_name_for_domain(eval, &args[0], true)?
            .name()
            .to_owned();
        let mut styles = Vec::new();
        let weight = lisp_face_attribute_value(&face_name, LFaceAttr::Weight, true);
        // GNU xfaces.c:4440-4445: `!UNSPECIFIEDP` and `!EQ(..., Qnormal)`.
        // An uninterned symbol named `normal` is not `Qnormal`.
        if weight.as_symbol_name(symbol_mode).is_some()
            && !face_value_is_sentinel(weight, FaceSentinel::Unspecified, symbol_mode)
            && !face_id_eq(weight, normal_id(), symbol_mode)
        {
            styles.push(Value::symbol("bold"));
        }
        let slant = lisp_face_attribute_value(&face_name, LFaceAttr::Slant, true);
        if slant.as_symbol_name(symbol_mode).is_some()
            && !face_value_is_sentinel(slant, FaceSentinel::Unspecified, symbol_mode)
            && !face_id_eq(slant, normal_id(), symbol_mode)
        {
            styles.push(Value::symbol("italic"));
        }
        return if styles.is_empty() {
            Ok(Value::NIL)
        } else {
            Ok(Value::list(styles))
        };
    }

    let frame_id = match args.get(1) {
        None => super::window_cmds::ensure_selected_frame_id(eval),
        Some(v) if v.is_nil() => super::window_cmds::ensure_selected_frame_id(eval),
        Some(frame) if live_frame_designator_in_state(&eval.frame_manager(), frame) => {
            frame_id_from_designator(frame)
                .expect("live frame designator should decode to frame id")
        }
        Some(other) => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), *other],
            ));
        }
    };
    let frame = eval
        .frame_manager()
        .get(frame_id)
        .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?;
    if frame.window_system.is_none() {
        // GNU `Fface_font` (xfaces.c) calls `lookup_named_face (..., true)`,
        // which signals "Invalid face" only when the name does not resolve to
        // any face. A face created at runtime via `make-face`/`defface` is a
        // valid (but on a TTY frame, unrealized) face, so it must return nil
        // rather than error. Use the full existence check, not just the
        // bootstrap built-in table.
        return match resolve_face_designator(eval, args[0], FaceAliasCyclePolicy::Signal)? {
            ResolvedFaceDesignator::Symbol(name) | ResolvedFaceDesignator::String(name) => {
                if face_exists_for_domain(name, false) {
                    Ok(Value::NIL)
                } else {
                    Err(invalid_face_error(name.symbol()))
                }
            }
            ResolvedFaceDesignator::Other(value) => Err(invalid_face_error(value)),
        };
    }

    let resolved_face = resolve_face_name_for_domain(eval, &args[0], false)?;
    let character = if let Some(character) = args.get(2).filter(|value| !value.is_nil()) {
        let code = neovm_eval::emacs_core::builtins::expect_character_code(character)? as u32;
        let Some(ch) = neovm_value::emacs_char::EmacsChar::from_code(code) else {
            return Ok(Value::NIL);
        };
        ch
    } else {
        // GNU Fface_font reports the realized ASCII font when CHARACTER is
        // omitted. An unresolved face's height is in tenths of points, not
        // an XLFD pixel size; fabricating a name corrupts window-font-*.
        neovm_value::emacs_char::EmacsChar::from_char('M')
    };
    let remapping_value = super::font::face_remapping_value_for_current_buffer(eval);
    let cache_stamp = if remapping_value.is_nil() {
        let stamp = super::font::frame_font_query_stamp(eval, frame_id);
        if let Some(stamp) = stamp.as_ref()
            && let Some(cached) = eval.frame_manager().get(frame_id).and_then(|frame| {
                frame.face_realization.font_query_cache.get_face_font(
                    stamp,
                    resolved_face.0,
                    character,
                )
            })
        {
            return Ok(cached);
        }
        stamp
    } else {
        None
    };
    let remapping = if remapping_value.is_nil() {
        FaceRemapping::new()
    } else {
        FaceRemapping::from_lisp_with_colors(&remapping_value, &eval.live_platform_colors_arc())
    };
    let face = FrameFaceView::new(eval, frame_id, false)
        .resolve_named_with_remapping(resolved_face.symbol(), &remapping);
    // Named `face-font` has no buffer position, so it stays on the implicit
    // fontset. Reuse the frame's realized font object cache instead of
    // allocating a throwaway font object and OTF capability cons tree per call.
    let font_name = resolve_font_match(eval, frame_id, character, &face, None, None)?
        .and_then(|matched| {
            let font_object = realized_face_font_object(eval, frame_id, &face, &matched);
            font_name_value(&font_object)
        })
        .unwrap_or(Value::NIL);
    if let Some(stamp) = cache_stamp
        && let Some(frame) = eval.frame_manager_mut().get_mut(frame_id)
    {
        frame.face_realization.font_query_cache.insert_face_font(
            &stamp,
            resolved_face.0,
            character,
            font_name,
        );
    }
    Ok(font_name)
}

/// `(internal-face-x-get-resource RESOURCE CLASS &optional FRAME)` -- validate
/// arguments (including GNU `decode_live_frame` on FRAME, src/xfaces.c:3997)
/// and return nil (X resource lookup is not implemented).
#[doc(hidden)]
pub fn builtin_internal_face_x_get_resource(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("internal-face-x-get-resource", &args, 2)?;
    expect_max_args("internal-face-x-get-resource", &args, 3)?;
    for arg in args.iter().take(2) {
        if !arg.is_string() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), *arg],
            ));
        }
    }
    if let Some(frame) = args.get(2)
        && !frame.is_nil()
        && !live_frame_designator_in_state(&ctx.frame_manager(), frame)
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *frame],
        ));
    }
    Ok(Value::NIL)
}

/// `(internal-set-font-selection-order ORDER)` -- validate order list shape and return nil.
#[doc(hidden)]
pub fn builtin_internal_set_font_selection_order(args: &[Value]) -> EvalResult {
    expect_args("internal-set-font-selection-order", &args, 1)?;
    let order = &args[0];
    if !order.is_nil() && !order.is_cons() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), *order],
        ));
    }

    let valid_keywords = [":width", ":height", ":weight", ":slant"];
    let valid = if let Some(values) = list_to_vec(order) {
        if values.len() == valid_keywords.len() {
            let mut seen = HashSet::default();
            values.iter().all(|value| {
                if let Some(id) = value.as_bare_keyword_id() {
                    let s = resolve_sym(id);
                    let key = if s.starts_with(':') {
                        s.to_owned()
                    } else {
                        format!(":{s}")
                    };
                    valid_keywords.contains(&key.as_str()) && seen.insert(key)
                } else {
                    false
                }
            })
        } else {
            false
        }
    } else {
        false
    };

    if valid {
        return Ok(Value::NIL);
    }

    if let Some(values) = list_to_vec(order) {
        if values.is_empty() {
            return Err(signal(
                "error",
                vec![Value::string("Invalid font sort order")],
            ));
        }
        let mut payload = vec![Value::string("Invalid font sort order")];
        payload.extend(values);
        return Err(signal("error", payload));
    }

    Err(signal(
        "error",
        vec![Value::string("Invalid font sort order"), *order],
    ))
}

fn apply_alternative_font_family_alist(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    raw: Value,
) -> EvalResult {
    let entries = proper_list_to_vec_or_listp_error(&raw)?;
    let mut normalized = Vec::with_capacity(entries.len());
    let mut alist = Vec::with_capacity(entries.len());
    for entry in entries {
        let members = proper_list_to_vec_or_listp_error(&entry)?;
        let mut converted = Vec::with_capacity(members.len());
        let mut names = Vec::with_capacity(members.len());
        for member in members {
            match member.kind() {
                ValueKind::String => {
                    // GNU's setter is `XSETCAR (tail2, Fintern (XCAR (tail2),
                    // Qnil))' (`src/xfaces.c:5877`): it interns each family
                    // STRING into `Vobarray', which is why loading faces.el
                    // makes "Sans Serif" an obarray member. Intern the real
                    // Emacs bytes (issue #131) and mark the membership the
                    // same Fintern does.
                    let sym = eval.obarray_mut().intern_member_lisp_value(member);
                    converted.push(Value::from_sym_id(sym));
                    names.push(sym);
                }
                _other => {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("stringp"), member],
                    ));
                }
            }
        }
        if let Some(name) = names.first().copied() {
            alist.push((name, names));
        }
        normalized.push(Value::list(converted));
    }
    // GNU `xfaces.c:5881` calls `free_all_realized_faces (Qnil)`, which
    // invalidates realized font selection caches (via `invalidate_font_selection_policy`
    // inside `replace_alternative_font_family_alist`) without resetting Lisp face
    // definitions in `FACE_ATTR_STATE`.
    replace_alternative_font_family_alist(alist);
    Ok(Value::list(normalized))
}

/// `(internal-set-alternative-font-family-alist ALIST)` -- normalize string
/// entries to symbols and return the normalized list.
#[doc(hidden)]
pub fn builtin_internal_set_alternative_font_family_alist(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("internal-set-alternative-font-family-alist", &args, 1)?;
    apply_alternative_font_family_alist(eval, args[0])
}

fn apply_alternative_font_registry_alist(raw: Value) -> EvalResult {
    let entries = proper_list_to_vec_or_listp_error(&raw)?;
    let mut normalized = Vec::with_capacity(entries.len());
    let mut alist = Vec::with_capacity(entries.len());
    for entry in entries {
        let members = proper_list_to_vec_or_listp_error(&entry)?;
        let mut converted = Vec::with_capacity(members.len());
        let mut names = Vec::with_capacity(members.len());
        for member in members {
            let downcased = neovm_eval::emacs_core::builtins::builtin_downcase(&[member])?;
            if let Some(text) = downcased.as_lisp_string() {
                // This static registry consumes bytes only. Retaining cloned
                // text-property Values would keep unrooted heap pointers.
                names.push(text.without_properties());
            }
            converted.push(downcased);
        }
        if names.len() == converted.len()
            && let Some(name) = names.first().cloned()
        {
            alist.push((name, names));
        }
        normalized.push(Value::list(converted));
    }
    // GNU `xfaces.c:5909` invalidates realized faces without resetting Lisp face
    // definitions in `FACE_ATTR_STATE`. `replace_alternative_font_registry_alist`
    // bumps `fontset_generation` under the registry write lock.
    replace_alternative_font_registry_alist(alist);
    Ok(Value::list(normalized))
}

/// `(internal-set-alternative-font-registry-alist ALIST)` -- downcase string
/// entries and return the normalized list.
#[doc(hidden)]
pub fn builtin_internal_set_alternative_font_registry_alist(args: &[Value]) -> EvalResult {
    expect_args("internal-set-alternative-font-registry-alist", &args, 1)?;
    apply_alternative_font_registry_alist(args[0])
}

// ---------------------------------------------------------------------------
// xfaces.c: x-load-color-file
// ---------------------------------------------------------------------------

/// `(x-load-color-file FILENAME)` — read an RGB color file (rgb.txt format)
/// and return an alist of `(NAME R G B)` entries.
///
/// Each line has the format `R G B  name` where R/G/B are 0-255 decimal.
/// Lines starting with `!` or `#` are comments and are skipped.
#[doc(hidden)]
pub fn builtin_x_load_color_file(args: &[Value]) -> EvalResult {
    expect_args("x-load-color-file", &args, 1)?;
    let filename = match args[0].kind() {
        ValueKind::String => font_string_text(&args[0]).expect("checked string"),
        _other => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), args[0]],
            ));
        }
    };

    // Expand the filename (resolve ~, relative paths, etc.)
    let expanded =
        neovm_eval::emacs_core::eval::data::file_name_expand::expand_file_name(&filename, None);
    let contents = match std::fs::read_to_string(&expanded) {
        Ok(s) => s,
        Err(_) => return Ok(Value::NIL),
    };

    let mut result = Value::NIL;
    // Build alist in reverse order, then reverse (or build in correct order
    // by collecting into vec and reversing).
    let mut entries: Vec<Value> = Vec::new();
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('#') {
            continue;
        }
        // Parse: R G B  color-name
        let mut parts = trimmed.splitn(4, char::is_whitespace);
        let r_str = match parts.next() {
            Some(s) if !s.is_empty() => s,
            _ => continue,
        };
        // Skip whitespace between fields
        let g_str = loop {
            match parts.next() {
                Some(s) if !s.is_empty() => break s,
                Some(_) => continue,
                None => break "",
            }
        };
        if g_str.is_empty() {
            continue;
        }
        let b_str = loop {
            match parts.next() {
                Some(s) if !s.is_empty() => break s,
                Some(_) => continue,
                None => break "",
            }
        };
        if b_str.is_empty() {
            continue;
        }
        let name_part = loop {
            match parts.next() {
                Some(s) if !s.is_empty() => break s,
                Some(_) => continue,
                None => break "",
            }
        };
        if name_part.is_empty() {
            continue;
        }

        let r: u16 = match r_str.parse() {
            Ok(v) => v,
            Err(_) => continue,
        };
        let g: u16 = match g_str.parse() {
            Ok(v) => v,
            Err(_) => continue,
        };
        let b: u16 = match b_str.parse() {
            Ok(v) => v,
            Err(_) => continue,
        };

        // Scale 0-255 to 0-65535 (same as Emacs: val * 257)
        let r16 = (r as i64) * 257;
        let g16 = (g as i64) * 257;
        let b16 = (b as i64) * 257;

        // Build (NAME R G B) as a proper list
        let color_entry = Value::cons(
            Value::string(name_part),
            Value::cons(
                Value::fixnum(r16),
                Value::cons(
                    Value::fixnum(g16),
                    Value::cons(Value::fixnum(b16), Value::NIL),
                ),
            ),
        );
        entries.push(color_entry);
    }

    // Build alist from entries (preserve file order)
    for entry in entries.into_iter().rev() {
        result = Value::cons(entry, result);
    }

    Ok(result)
}

#[cfg(test)]
#[path = "tests/xfaces_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/builtins_test.rs"]
mod builtins_test;

#[cfg(test)]
#[path = "tests/font_size_test.rs"]
mod font_size_test;

#[cfg(test)]
#[path = "tests/font_remapping_test.rs"]
mod font_remapping_test;

#[cfg(test)]
#[path = "tests/gc_tls_ownership_test.rs"]
mod gc_tls_ownership_tests;

/// Carrier park: forget the installed face-attribute registry handle (a
/// plain store). The next activation installs the new owner's handle.
#[doc(hidden)]
pub fn park_carrier_tls() {
    FACE_ATTR_STATE.with(HeapRegistrySlot::park);
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        h,
        FACE_ATTR_STATE.with(|slot| slot.installed_heap_identity().unwrap_or(0) as u64),
    );
}
