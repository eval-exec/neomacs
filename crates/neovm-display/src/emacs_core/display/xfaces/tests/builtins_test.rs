//! Tests for the xfaces.c builtin surface (moved from font_test.rs).

use super::*;
use crate::emacs_core::font::*;
use crate::face::{Color, FaceAttrValue, FaceHeight};

/// Test view of the live family capture, matching the removed production
/// wrapper's infallible shape. The registry is always readable in tests.
fn alternative_font_families(family: &str) -> Vec<String> {
    capture_alternative_font_families(family)
        .expect("alternative family registry")
        .iter()
        .map(|name| name.to_string())
        .collect()
}
use crate::test_utils::xfaces_upper_layer_helpers::LiveFrameFontDisplayHost;
use crate::test_utils::xfaces_upper_layer_helpers::{
    ensure_selected_gui_frame, resolved_frame_font,
};
use crate::window::{FRAME_ID_BASE, FrameParam};
use neovm_edit::buffer::{Buffer, CharPos0, CharRange};
use neovm_eval::emacs_core::eval::data::face_registry::FIRST_DYNAMIC_FACE_ID;
use neovm_eval::emacs_core::eval::{Context, FontPxProbeResult, ResolvedFontMatch};
use neovm_value::error::{FlowKind, FlowResultExt as _};
use neovm_value::value::{ValueKind, VecLikeType};

macro_rules! call_font_builtin {
    ($builtin:ident, $args:expr) => {{
        let mut eval = Context::new(crate::test_utils::unit_runtime());
        let args = $args;
        $builtin(&mut eval, &args)
    }};
}

fn buffer_char_pos_to_byte(buffer: &Buffer, char_pos: usize) -> usize {
    buffer
        .char_pos_to_emacs_byte_pos_clamped(CharPos0::new(char_pos))
        .get()
}

fn install_font_at_display_host(eval: &mut Context, family: &str) {
    eval.set_display_host(Box::new(LiveFrameFontDisplayHost {
        realized: Some(resolved_frame_font(
            family,
            "TestFont-Regular",
            100,
            FontPxProbeResult {
                pixel_size: 14,
                height: 17,
                ascent: 13,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
        )),
    }));
}

#[test]
fn clear_font_cache_preserves_lisp_face_definitions_and_attributes() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let face_name = "__neovm_clear_font_cache_unit_test";
    let _ = builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let _ = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":foreground"),
            Value::string("white"),
        ],
    )
    .unwrap();
    let _ = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":weight"),
            Value::symbol("bold"),
            Value::T,
        ],
    )
    .unwrap();
    let face_id_before = builtin_face_id(&[Value::symbol(face_name)]).unwrap();

    let face_sym = neovm_value::intern::intern(face_name);
    FACE_ATTR_STATE.with(|slot| {
        let state = slot.borrow();
        assert!(state.created_lisp_faces.contains(&face_sym));
        assert!(state.created_face_ids.contains_key(&face_sym));
        assert!(!state.selected_overrides.is_empty());
        assert!(!state.defaults_overrides.is_empty());
    });

    // GNU `Fclear_font_cache` (`src/font.c:4576-4586`) clears only per-frame
    // font caches and never resets Lisp face definitions or attribute overrides.
    let result = clear_font_cache(&mut eval, &[]).unwrap();
    assert!(result.is_nil());

    FACE_ATTR_STATE.with(|slot| {
        let state = slot.borrow();
        assert!(state.created_lisp_faces.contains(&face_sym));
        assert!(state.created_face_ids.contains_key(&face_sym));
        assert!(state.next_created_face_id > FIRST_DYNAMIC_FACE_ID);
        assert!(state.selected_overrides.contains_key(&face_sym));
        assert!(state.defaults_overrides.contains_key(&face_sym));
    });
    assert_eq!(
        builtin_face_id(&[Value::symbol(face_name)]).unwrap(),
        face_id_before
    );
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[Value::symbol(face_name), Value::keyword(":foreground")]
        )
        .unwrap(),
        Value::string("white")
    );
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol(face_name),
                Value::keyword(":weight"),
                Value::T,
            ]
        )
        .unwrap(),
        Value::symbol("bold")
    );
    clear_font_cache_state();
}

#[test]
fn set_lisp_face_attribute_bumps_face_change_count() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let face_name = "__neovm_incr_layout_probe_face";
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();

    // Changing a face attribute must advance the global face-change counter:
    // incremental redisplay's retained key compares `face_change_count` and
    // drops matrices when set-face-attribute / theme load mutates appearance
    // in place (spec §4.2 escalation — the hash cannot backstop face drift).
    let before = eval.face_change_count_for_test();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":foreground"),
            Value::string("green"),
        ],
    )
    .unwrap();
    let after = eval.face_change_count_for_test();
    assert!(
        after > before,
        "set-face-attribute must bump face_change_count (before={before} after={after})"
    );
}

#[test]
fn frame_face_attribute_setter_defers_runtime_realization_until_redisplay() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = Value::make_frame(frame_id.0);
    let face_name = "__neovm_deferred_face_realization";

    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name), frame]).unwrap();
    let before = eval.face_change_count_for_test();

    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":foreground"),
            Value::string("#51afef"),
            frame,
        ],
    )
    .unwrap();

    let vector = lookup_frame_lisp_face_vector(&eval, frame_id, face_name)
        .expect("frame-local Lisp face vector");
    assert_eq!(
        lisp_face_vector_attr(vector, LFaceAttr::Foreground),
        Some(Value::string("#51afef")),
        "the GNU-shaped frame-local Lisp face vector is authoritative",
    );
    assert!(
        eval.face_change_count_for_test() > before,
        "the setter must dirty redisplay"
    );
    assert_eq!(
        eval.face_table().resolve(face_name).foreground,
        None,
        "the setter must not eagerly mutate redisplay's derived face table",
    );
}

#[test]
fn created_face_runtime_state_uses_symbol_identity() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();
    let face_name = "__neovm_symbol_runtime_face";
    let face_symbol = neovm_value::intern::intern(face_name);
    let mut eval = Context::new(crate::test_utils::unit_runtime());

    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":foreground"),
            Value::string("green"),
        ],
    )
    .unwrap();

    FACE_ATTR_STATE.with(|slot| {
        assert!(slot.borrow().created_lisp_faces.contains(&face_symbol));
    });
    FACE_ATTR_STATE.with(|slot| {
        assert!(slot.borrow().created_face_ids.contains_key(&face_symbol));
    });
    FACE_ATTR_STATE.with(|slot| {
        let state = slot.borrow();
        assert_eq!(
            state
                .selected_overrides
                .get(&face_symbol)
                .and_then(|attrs| attrs.get(&crate::face::LFaceAttr::Foreground))
                .copied(),
            Some(Value::string("green"))
        );
    });
}

#[test]
fn font_at_eval_returns_font_object_for_multibyte_buffer_face() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    install_font_at_display_host(&mut eval, "Serif");

    let face = Value::symbol("font-at-buffer-face");
    builtin_internal_make_lisp_face(&mut eval, &[face]).unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[face, Value::keyword("family"), Value::string("Serif")],
    )
    .unwrap();

    let buffer = eval
        .edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer for font-at buffer test");
    buffer.insert("a好b");
    let start = buffer_char_pos_to_byte(buffer, 1);
    let end = buffer_char_pos_to_byte(buffer, 2);
    buffer.text_props_put_property_in_emacs_byte_range(
        neovm_edit::buffer::EmacsByteRange::from_usize(start, end),
        Value::symbol("face"),
        face,
    );

    let font = font_at(&mut eval, &[Value::fixnum(2)]).unwrap();
    assert!(
        fontp(&[font, Value::symbol("font-object")])
            .unwrap()
            .is_truthy()
    );
    assert_eq!(
        font_get(&[font, Value::keyword("family")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("Serif")
    );
}

#[test]
fn font_at_eval_returns_font_object_for_multibyte_string_face() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    install_font_at_display_host(&mut eval, "Serif");

    let face = Value::symbol("font-at-string-face");
    builtin_internal_make_lisp_face(&mut eval, &[face]).unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[face, Value::keyword("family"), Value::string("Serif")],
    )
    .unwrap();

    let string = Value::string("a好b");
    if !string.is_string() {
        panic!("expected string value");
    };
    let mut table = neovm_edit::buffer::TextPropertyTable::new();
    let start = 1;
    let end = 2;
    table.put_property_in_char_range(
        CharRange::from_usize(start, end),
        Value::symbol("face"),
        face,
    );
    neovm_value::value::set_string_text_properties_table_for_value(string, table);

    let font = font_at(&mut eval, &[Value::fixnum(1), Value::NIL, string]).unwrap();
    assert!(
        fontp(&[font, Value::symbol("font-object")])
            .unwrap()
            .is_truthy()
    );
    assert_eq!(
        font_get(&[font, Value::keyword("family")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("Serif")
    );
}

#[test]
fn font_at_eval_preserves_raw_unibyte_string_face() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    install_font_at_display_host(&mut eval, "Serif");

    let face = Value::symbol("font-at-raw-string-face");
    builtin_internal_make_lisp_face(&mut eval, &[face]).unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[face, Value::keyword("family"), Value::string("Serif")],
    )
    .unwrap();

    let string = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF,
    ]));
    let char_len = string.as_lisp_string().expect("font test string").schars();
    let mut table = neovm_edit::buffer::TextPropertyTable::new();
    table.put_property_in_char_range(
        CharRange::from_usize(0, char_len),
        Value::symbol("face"),
        face,
    );
    neovm_value::value::set_string_text_properties_table_for_value(string, table);

    let font = font_at(&mut eval, &[Value::fixnum(0), Value::NIL, string]).unwrap();
    assert!(
        fontp(&[font, Value::symbol("font-object")])
            .unwrap()
            .is_truthy()
    );
    assert_eq!(
        font_get(&[font, Value::keyword("family")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("Serif")
    );
}

#[test]
fn internal_lisp_face_p_symbol_returns_face_vector() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol("default")]).unwrap();
    let values = match result.kind() {
        ValueKind::Veclike(VecLikeType::Vector) => result.as_vector_data().unwrap().clone(),
        _ => panic!("expected vector"),
    };
    assert_eq!(values.len(), LISP_FACE_VECTOR_LEN);
    assert_eq!(values[0].as_bare_symbol_name(), Some("face"));
}

#[test]
fn internal_lisp_face_p_resolves_face_alias_chains() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let target = Value::symbol("__neovm_face_alias_target");
    let intermediate = Value::symbol("__neovm_face_alias_intermediate");
    let alias = Value::symbol("__neovm_face_alias");

    builtin_internal_make_lisp_face(&mut eval, &[target]).unwrap();
    eval.obarray_mut()
        .put_property("__neovm_face_alias_intermediate", "face-alias", target)
        .unwrap();
    eval.obarray_mut()
        .put_property("__neovm_face_alias", "face-alias", intermediate)
        .unwrap();

    let target_vector = builtin_internal_lisp_face_p(&mut eval, &[target]).unwrap();
    let alias_vector = builtin_internal_lisp_face_p(&mut eval, &[alias]).unwrap();
    assert!(
        neovm_value::value::eq_value(&alias_vector, &target_vector),
        "a face alias chain must return the canonical target's live face vector",
    );
}

#[test]
fn internal_lisp_face_p_rejects_circular_face_aliases() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let first = Value::symbol("__neovm_circular_face_alias_a");
    let second = Value::symbol("__neovm_circular_face_alias_b");

    eval.obarray_mut()
        .put_property("__neovm_circular_face_alias_a", "face-alias", second)
        .unwrap();
    eval.obarray_mut()
        .put_property("__neovm_circular_face_alias_b", "face-alias", first)
        .unwrap();

    match builtin_internal_lisp_face_p(&mut eval, &[first]).kinded() {
        Err(FlowKind::Signal(signal)) => {
            assert_eq!(signal.symbol_name(), "circular-list");
            assert_eq!(signal.data, vec![first]);
        }
        other => panic!("expected circular-list for a face alias cycle, got {other:?}"),
    }
}

#[test]
fn internal_lisp_face_p_non_symbol() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_internal_lisp_face_p(&mut eval, &[Value::fixnum(42)]).unwrap();
    assert!(result.is_nil());
}

/// Regression guard for the `internal-lisp-face-p` hotspot fix.
///
/// The predicate used to re-seed `face--new-frame-defaults` on every call --
/// rebuilding a cons + a fresh lface vector for *every* known face only to
/// discard them -- and routed known faces through the create-on-miss `ensure`
/// path. That made it the top self-time hotspot (~300us/call, ~150x a raw
/// gethash). GNU's `Finternal_lisp_face_p` is a single allocation-free,
/// symbol-keyed hash read. Lock in that contract: a known face returns the live
/// table vector *by identity* (proving no per-call allocation/copy), and neither
/// a hit nor an unknown miss ever mutates the table.
#[test]
fn internal_lisp_face_p_is_a_pure_read_of_the_live_table() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());

    let table = eval
        .obarray()
        .symbol_value_copied("face--new-frame-defaults")
        .expect("face--new-frame-defaults is bound at startup");
    let count_before = table.as_hash_table().expect("hash table").data.len();

    // Known face: the returned vector must be eq-identical to the entry already
    // stored in the table -- i.e. read straight from the canonical store, not a
    // freshly allocated or seeded copy.
    let hit = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol("default")]).unwrap();
    assert!(hit.is_vector());
    let live = crate::emacs_core::xfaces::lookup_face_new_frame_defaults_vector(
        &eval,
        Value::symbol("default"),
    )
    .expect("default face present in table");
    assert!(
        neovm_value::value::eq_value(&hit, &live),
        "predicate must return the live table vector by identity, not a copy",
    );

    // Unknown face: nil, and no entry gets created for it.
    let miss = builtin_internal_lisp_face_p(
        &mut eval,
        &[Value::symbol("__neovm_pure_read_unknown_face")],
    )
    .unwrap();
    assert!(miss.is_nil());

    let count_after = table.as_hash_table().expect("hash table").data.len();
    assert_eq!(
        count_before, count_after,
        "internal-lisp-face-p must not mutate face--new-frame-defaults",
    );

    // Red-capable guard for the allocation storm itself: the old form re-seeded
    // the table on every call, allocating a cons + a fresh lface vector for each
    // of ~190 faces (~40 KB of tagged-heap garbage per call). The GNU-shaped read
    // path allocates nothing. `total_allocated_bytes` is monotonic across GC, so
    // the delta over a batch is a stable signal. Old: ~500 * 40 KB ~= 20 MB; new:
    // ~0. The 100 KB bound sits ~200x below the old cost and far above any
    // incidental allocation, so it separates the two without flaking.
    let bytes_before =
        unsafe { neovm_value::tagged::gc::with_tagged_heap(|heap| heap.total_allocated_bytes()) };
    let default_sym = Value::symbol("default");
    for _ in 0..500 {
        let v = builtin_internal_lisp_face_p(&mut eval, &[default_sym]).unwrap();
        assert!(v.is_vector());
    }
    let bytes_after =
        unsafe { neovm_value::tagged::gc::with_tagged_heap(|heap| heap.total_allocated_bytes()) };
    let grew = bytes_after.saturating_sub(bytes_before);
    assert!(
        grew < 100_000,
        "internal-lisp-face-p must be an allocation-free read; 500 calls grew the \
         tagged heap by {grew} bytes (a re-seed/create-on-miss regression)",
    );
}

#[test]
fn internal_lisp_face_p_nil_returns_nil() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_internal_lisp_face_p(&mut eval, &[Value::NIL]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_lisp_face_p_rejects_non_nil_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result =
        builtin_internal_lisp_face_p(&mut eval, &[Value::symbol("default"), Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn internal_lisp_face_p_with_frame_designator_returns_resolved_vector() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);

    let result = builtin_internal_lisp_face_p(
        &mut eval,
        &[Value::symbol("default"), Value::make_frame(frame_id.0)],
    )
    .unwrap();
    let values = match result.kind() {
        ValueKind::Veclike(VecLikeType::Vector) => result.as_vector_data().unwrap().clone(),
        _ => panic!("expected vector"),
    };
    assert_eq!(values[0].as_bare_symbol_name(), Some("face"));
    assert_eq!(values[1].as_utf8_str(), Some("default"));
    assert_eq!(values[2].as_utf8_str(), Some("default"));
    assert_eq!(values[3].as_bare_symbol_name(), Some("normal"));
    assert_eq!(values[4].as_int(), Some(1));
    assert_eq!(values[5].as_bare_symbol_name(), Some("normal"));
    assert_eq!(values[8].as_bare_symbol_name(), Some("nil"));
    assert!(values[9].as_utf8_str().is_some());
    assert!(values[10].as_utf8_str().is_some());
}

/// Regression guard for the fast-path/known-set desync the footgun review found:
/// `internal-lisp-face-p`'s fast path reads the `face--new-frame-defaults` table,
/// but `clear_created_lisp_face` (source unload) only clears the created-face set.
/// Without also removing the table entry the predicate keeps reporting a stale
/// face (a table hit short-circuits the known-set gate). Assert removal keeps the
/// two stores in agreement.
#[test]
fn internal_lisp_face_p_returns_nil_after_face_table_entry_removed() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_face_unload_desync_test";
    let mut eval = Context::new(crate::test_utils::unit_runtime());

    // Create it: predicate sees it (table entry + created-set both present).
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    assert!(
        builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)])
            .unwrap()
            .is_vector(),
        "freshly made face must be visible to internal-lisp-face-p"
    );

    // Unload it exactly as the source-unload path now does: drop from the
    // created-set AND the canonical table.
    clear_created_lisp_face(face_name);
    crate::emacs_core::xfaces::remove_face_new_frame_defaults_entry(&eval, face_name);

    // The fast path must now agree that the face is gone (would return the stale
    // vector if the table entry had been left behind).
    assert!(
        builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)])
            .unwrap()
            .is_nil(),
        "internal-lisp-face-p must return nil after the face is unloaded"
    );
}

#[test]
fn internal_make_lisp_face_creates_symbol_visible_to_internal_lisp_face_p() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_make_face_unit_test";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let made = builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    assert!(made.is_vector());
    let exists = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    assert!(exists.is_vector());
    assert_eq!(
        eval.obarray().get_property(face_name, "face"),
        face_id_for_name(face_name).map(Value::fixnum),
    );
}

#[test]
fn internal_lisp_face_p_without_frame_returns_global_lface_attributes() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();

    let face_name = "__neovm_global_lface_attrs_unit_test";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":weight"),
            Value::symbol("bold"),
            Value::fixnum(0),
        ],
    )
    .unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":slant"),
            Value::symbol("italic"),
            Value::fixnum(0),
        ],
    )
    .unwrap();

    let result = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let values = match result.kind() {
        ValueKind::Veclike(VecLikeType::Vector) => result.as_vector_data().unwrap().clone(),
        _ => panic!("expected vector"),
    };
    assert_eq!(values[5].as_bare_symbol_name(), Some("bold"));
    assert_eq!(values[6].as_bare_symbol_name(), Some("italic"));
}

#[test]
fn internal_set_lisp_face_attribute_accepts_gnu_font_style_aliases() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();

    let face_name = "__neovm_lface_style_aliases_unit_test";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();

    for (attr, value) in [
        (":weight", "ultra-heavy"),
        (":slant", "ro"),
        (":width", "wide"),
    ] {
        builtin_internal_set_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol(face_name),
                Value::keyword(attr),
                Value::symbol(value),
                Value::fixnum(0),
            ],
        )
        .unwrap();
    }

    let result = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let values = result.as_vector_data().expect("lface vector").clone();
    assert_eq!(values[3].as_bare_symbol_name(), Some("wide"));
    assert_eq!(values[5].as_bare_symbol_name(), Some("ultra-heavy"));
    assert_eq!(values[6].as_bare_symbol_name(), Some("ro"));
}

#[test]
fn internal_set_lisp_face_attribute_rejects_numeric_weight_like_gnu() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();

    let face_name = "__neovm_lface_numeric_weight_unit_test";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();

    let result = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":weight"),
            Value::fixnum(700),
            Value::fixnum(0),
        ],
    );
    assert!(result.is_err());
}

#[test]
fn internal_set_lisp_face_attribute_mutates_live_global_lface_vector() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();

    let face_name = "__neovm_live_global_lface_vector_unit_test";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let vector = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)]).unwrap();

    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":weight"),
            Value::symbol("unspecified"),
            Value::fixnum(0),
        ],
    )
    .unwrap();

    let values = vector.as_vector_data().unwrap().clone();
    assert_eq!(values[5].as_bare_symbol_name(), Some(":ignore-defface"));
}

#[test]
fn copy_to_defaults_keeps_ignore_defface_stored_and_get_returns_unspecified() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let source = "__neovm_copy_defaults_source";
    let target = "__neovm_copy_defaults_target";
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(source)]).unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(source),
            Value::keyword(":underline"),
            Value::symbol("unspecified"),
            Value::T,
        ],
    )
    .unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(source),
            Value::keyword(":inherit"),
            Value::symbol("unspecified"),
            Value::T,
        ],
    )
    .unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(source),
            Value::keyword(":weight"),
            Value::symbol("normal"),
            Value::T,
        ],
    )
    .unwrap();

    builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol(source),
            Value::symbol(target),
            Value::T,
            Value::NIL,
        ],
    )
    .unwrap();

    let stored = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(target)]).unwrap();
    let slots = stored.as_vector_data().unwrap();
    assert_eq!(
        slots
            .at(crate::face::LFaceAttr::Underline as usize)
            .as_bare_symbol_name(),
        Some(":ignore-defface"),
        "the defaults vector keeps the sentinel GNU stores"
    );
    assert_eq!(
        slots
            .at(crate::face::LFaceAttr::Inherit as usize)
            .as_bare_symbol_name(),
        Some(":ignore-defface")
    );
    assert_eq!(
        slots
            .at(crate::face::LFaceAttr::Weight as usize)
            .as_bare_symbol_name(),
        Some("normal")
    );

    for attr in [":underline", ":inherit"] {
        let presented = builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[Value::symbol(target), Value::keyword(attr), Value::T],
        )
        .unwrap();
        assert_eq!(
            presented.as_bare_symbol_name(),
            Some("unspecified"),
            "{attr} is presented as unspecified"
        );
    }

    let frame =
        Value::make_frame(crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0);
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(source),
            Value::keyword(":underline"),
            Value::symbol("unspecified"),
            frame,
        ],
    )
    .unwrap();
    let frame_target = "__neovm_copy_frame_target";
    builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol(source),
            Value::symbol(frame_target),
            frame,
            Value::NIL,
        ],
    )
    .unwrap();
    let frame_stored =
        builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(frame_target), frame]).unwrap();
    assert_eq!(
        frame_stored
            .as_vector_data()
            .unwrap()
            .at(crate::face::LFaceAttr::Underline as usize)
            .as_bare_symbol_name(),
        Some("unspecified"),
        "a live frame does not gain :ignore-defface from an unspecified copy"
    );
    let frame_presented = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(frame_target),
            Value::keyword(":underline"),
            frame,
        ],
    )
    .unwrap();
    assert_eq!(frame_presented.as_bare_symbol_name(), Some("unspecified"));
}

#[test]
fn internal_copy_lisp_face_keeps_global_and_frame_domains_separate() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame =
        Value::make_frame(crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0);
    let face_name = "__neovm_copy_face_domains_unit_test";

    builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol("bold"),
            Value::symbol(face_name),
            frame,
            Value::NIL,
        ],
    )
    .unwrap();

    let frame_vector =
        builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name), frame]).unwrap();
    let global_vector =
        builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    assert_eq!(
        frame_vector
            .as_vector_data()
            .unwrap()
            .at(5)
            .as_bare_symbol_name(),
        Some("bold")
    );
    assert_eq!(
        global_vector
            .as_vector_data()
            .unwrap()
            .at(5)
            .as_bare_symbol_name(),
        Some("unspecified")
    );
}

#[test]
fn internal_make_lisp_face_publishes_known_face_id_property() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let made = builtin_internal_make_lisp_face(&mut eval, &[Value::symbol("default")]).unwrap();
    assert!(made.is_vector());
    assert_eq!(
        eval.obarray().get_property("default", "face"),
        Some(Value::fixnum(0))
    );
}

#[test]
fn internal_make_lisp_face_sets_gnu_face_id_symbol_property() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let face_name = "__neovm_make_face_id_property_unit_test";
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();

    let face_id = eval
        .obarray()
        .get_property(face_name, "face")
        .and_then(|value| value.as_int())
        .expect("new Lisp face should publish its GNU face id");
    assert_eq!(Some(face_id), face_id_for_name(face_name));

    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let repeated_face_id = eval
        .obarray()
        .get_property(face_name, "face")
        .and_then(|value| value.as_int())
        .expect("existing Lisp face should keep its GNU face id");
    assert_eq!(repeated_face_id, face_id);
}

#[test]
fn internal_make_lisp_face_rejects_non_symbol_and_non_nil_frame() {
    crate::test_utils::init_test_tracing();
    assert!(
        call_font_builtin!(builtin_internal_make_lisp_face, vec![Value::string("foo")]).is_err()
    );
    assert!(
        call_font_builtin!(
            builtin_internal_make_lisp_face,
            vec![Value::symbol("foo"), Value::fixnum(1)]
        )
        .is_err()
    );
}

#[test]
fn internal_copy_lisp_face_returns_to_when_frame_t() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol("bold"),
            Value::symbol("my-face"),
            Value::T,
            Value::NIL,
        ],
    )
    .unwrap();
    assert_eq!(result.as_bare_symbol_name(), Some("my-face"));
}

#[test]
fn internal_copy_lisp_face_sets_gnu_face_id_symbol_property() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let face_name = "__neovm_copy_face_id_property_unit_test";
    builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol("bold"),
            Value::symbol(face_name),
            Value::T,
            Value::NIL,
        ],
    )
    .unwrap();

    let face_id = eval
        .obarray()
        .get_property(face_name, "face")
        .and_then(|value| value.as_int())
        .expect("copied Lisp face should publish its GNU face id");
    assert_eq!(Some(face_id), face_id_for_name(face_name));
}

#[test]
fn internal_copy_lisp_face_copies_frame_spec_without_runtime_realization() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = Value::make_frame(frame_id.0);
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("bold"),
            Value::keyword("family"),
            Value::string("Serif"),
            frame,
        ],
    )
    .unwrap();

    let copied = builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol("bold"),
            Value::symbol("copied-face"),
            frame,
            Value::NIL,
        ],
    )
    .unwrap();
    assert_eq!(copied.as_bare_symbol_name(), Some("copied-face"));
    let vector = lookup_frame_lisp_face_vector(&eval, frame_id, "copied-face")
        .expect("copied frame-local Lisp face vector");
    assert_eq!(
        lisp_face_vector_attr(vector, LFaceAttr::Family),
        Some(Value::string("Serif")),
    );
    assert_eq!(
        eval.face_table().resolve("copied-face").family,
        None,
        "copying a Lisp face must not eagerly mutate redisplay's derived table",
    );
    assert_eq!(
        eval.face_table().resolve("copied-face").weight,
        None,
        "even a standard source face must stay unrealized until redisplay",
    );
}

#[test]
fn internal_copy_lisp_face_rejects_non_t_frame_designator() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_copy_lisp_face,
        vec![
            Value::symbol("default"),
            Value::symbol("my-face"),
            Value::NIL,
            Value::NIL,
        ]
    );
    assert!(result.is_err());
}

#[test]
fn internal_copy_lisp_face_validates_new_frame_when_frame_designator_used() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = Value::make_frame(frame_id.0);
    let err_t = builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::symbol("my-face"),
            frame,
            Value::T,
        ],
    );
    assert!(err_t.is_err());

    let err_small_int = builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::symbol("my-face"),
            frame,
            Value::fixnum(1),
        ],
    );
    assert!(err_small_int.is_err());

    let ok = builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::symbol("my-face"),
            frame,
            frame,
        ],
    )
    .unwrap();
    assert_eq!(ok.as_bare_symbol_name(), Some("my-face"));
}

#[test]
fn internal_copy_lisp_face_uses_symbol_checks_before_frame_checks() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_copy_lisp_face,
        vec![
            Value::fixnum(1),
            Value::symbol("my-face"),
            Value::NIL,
            Value::NIL,
        ]
    );
    assert!(result.is_err());
}

#[test]
fn internal_set_lisp_face_attribute_returns_value() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_set_attr_unit_test";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword("foreground"),
            Value::string("white"),
        ],
    )
    .unwrap();
    assert_eq!(result.as_bare_symbol_name(), Some(face_name));
}

#[test]
fn internal_get_lisp_face_attribute_default_foreground() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[Value::symbol("default"), Value::keyword(":foreground")],
    )
    .unwrap();
    assert_eq!(result.as_utf8_str(), Some("unspecified-fg"));
}

#[test]
fn internal_get_lisp_face_attribute_mode_line_returns_unspecified() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[Value::symbol("mode-line"), Value::keyword(":foreground")],
    )
    .unwrap();
    // GNU `internal-get-lisp-face-attribute` returns the LISP face's slot (never
    // the realized face), so mode-line's unset `:foreground` reports as
    // `unspecified` here rather than the color it happens to realize to on a
    // color-capable display (fixed in a604c3a19; matches this test's own name).
    assert_eq!(result.as_bare_symbol_name(), Some("unspecified"));
}

#[test]
fn internal_get_lisp_face_attribute_defaults_frame_returns_unspecified() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let result = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword(":foreground"),
            Value::T,
        ],
    )
    .unwrap();
    assert_eq!(result.as_bare_symbol_name(), Some("unspecified"));
}

#[test]
fn internal_get_lisp_face_attribute_invalid_face_errors() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_get_lisp_face_attribute,
        vec![Value::symbol("unknown-face"), Value::keyword(":foreground"),]
    );
    assert!(result.is_err());
}

#[test]
fn internal_get_lisp_face_attribute_invalid_plist_face_spreads_signal_data() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let face = Value::list(vec![
        Value::keyword(":background"),
        Value::string("yellow"),
        Value::keyword(":background"),
        Value::string("red"),
    ]);

    let result =
        builtin_internal_get_lisp_face_attribute(&mut eval, &[face, Value::keyword(":background")]);
    let result = result.kinded();
    let Err(FlowKind::Signal(signal)) = result else {
        panic!("expected invalid face signal");
    };

    assert_eq!(signal.symbol_name(), "error");
    assert_eq!(signal.data[0].as_utf8_str(), Some("Invalid face"));
    assert_eq!(signal.data[1], Value::keyword(":background"));
    assert_eq!(signal.data[2].as_utf8_str(), Some("yellow"));
    assert_eq!(signal.data[3], Value::keyword(":background"));
    assert_eq!(signal.data[4].as_utf8_str(), Some("red"));
}

#[test]
fn internal_get_lisp_face_attribute_invalid_attr_errors() {
    crate::test_utils::init_test_tracing();
    let wrong_type = call_font_builtin!(
        builtin_internal_get_lisp_face_attribute,
        vec![Value::symbol("default"), Value::fixnum(1)]
    );
    assert!(wrong_type.is_err());

    let invalid_name = call_font_builtin!(
        builtin_internal_get_lisp_face_attribute,
        vec![Value::symbol("default"), Value::symbol("bogus"),]
    );
    assert!(invalid_name.is_err());
}

#[test]
fn internal_set_lisp_face_attribute_font_object_derives_font_related_attrs() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // GNU derives font-related attributes from `:font' only on a window-system
    // frame (`Finternal_set_lisp_face_attribute': `FRAME_WINDOW_P (f1)' before
    // `set_lface_from_font'). On the initial tty frame GNU 31.0.90 --batch
    // leaves the face untouched: family "default", height 1, :font
    // unspecified. On a GUI frame the same call derives family/weight/height
    // (verified against a running GNU frame), which is what this test models.
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .window_system = Some(Value::symbol("neo"));
    let mut font_face = RuntimeFace::new("default");
    font_face.family = Some(Value::string("Hack"));
    font_face.weight = Some(FontWeight::NORMAL);
    font_face.slant = Some(FontSlant::Normal);
    font_face.width = Some(FontWidth::Normal);
    font_face.height = Some(FaceHeight::Absolute(102));
    let font_object = build_font_object(&font_face);
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("font"),
            font_object,
        ],
    )
    .unwrap();

    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[Value::symbol("default"), Value::keyword(":family"),]
        )
        .unwrap()
        .as_utf8_str(),
        Some("Hack")
    );
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[Value::symbol("default"), Value::keyword(":weight"),]
        )
        .unwrap()
        .as_bare_symbol_name(),
        Some("regular")
    );
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[Value::symbol("default"), Value::keyword(":height"),]
        )
        .unwrap()
        .as_int(),
        Some(102)
    );
}

#[test]
fn internal_set_lisp_face_attribute_default_font_spec_float_size_derives_absolute_height() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // GNU derives font-related attributes from `:font' only on a window-system
    // frame (`Finternal_set_lisp_face_attribute': `FRAME_WINDOW_P (f1)' before
    // `set_lface_from_font'). On the initial tty frame GNU 31.0.90 --batch
    // leaves the face untouched: family "default", height 1, :font
    // unspecified. On a GUI frame the same call derives family/weight/height
    // (verified against a running GNU frame), which is what this test models.
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .window_system = Some(Value::symbol("neo"));
    let font_spec = font_spec(&[
        Value::keyword("family"),
        Value::string("Monospace"),
        Value::keyword("size"),
        Value::make_float(13.0),
        Value::keyword("weight"),
        Value::symbol("semi-light"),
    ])
    .expect("create font spec");

    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[Value::symbol("default"), Value::keyword("font"), font_spec],
    )
    .expect("font-spec float :size should not become a relative default face height");

    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[Value::symbol("default"), Value::keyword(":family"),]
        )
        .expect("default face family")
        .as_utf8_str(),
        Some("Monospace")
    );
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[Value::symbol("default"), Value::keyword(":height"),]
        )
        .expect("default face height")
        .as_int(),
        Some(130)
    );
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[Value::symbol("default"), Value::keyword(":weight"),]
        )
        .expect("default face weight")
        .as_bare_symbol_name(),
        Some("semi-light")
    );
}

#[test]
fn internal_set_lisp_face_attribute_eval_uses_live_frame_font_parameter_for_default_face() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let font_name = Value::string("-*-Hack-regular-normal-*-*-102-*-*-*-m-0-iso10646-1");
    let mut font_face = RuntimeFace::new("default");
    font_face.family = Some(Value::string("Hack"));
    font_face.weight = Some(FontWeight::NORMAL);
    font_face.slant = Some(FontSlant::Normal);
    font_face.width = Some(FontWidth::Normal);
    font_face.height = Some(FaceHeight::Absolute(102));
    let font_object = build_font_object(&font_face);

    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.window_system = Some(Value::symbol("neo"));
        frame.set_parameter(Value::symbol("font"), font_name);
        frame.frame_font = Some(font_object);
    }

    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("font"),
            font_name,
            Value::make_frame(frame_id.0),
        ],
    )
    .expect("set live default face font");

    let public_font = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword(":font"),
            Value::make_frame(frame_id.0),
        ],
    )
    .expect("default face font");
    let internal_font = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.frame_font)
        .expect("FRAME_FONT");
    assert_eq!(public_font, internal_font);
    assert_eq!(
        font_get(&[internal_font, Value::keyword(":family")])
            .expect("default face font family")
            .as_bare_symbol_name(),
        Some("Hack")
    );
    assert_eq!(
        font_get(&[internal_font, Value::keyword(":size"),])
            .expect("default face font size")
            .as_int(),
        Some(102)
    );
    assert_eq!(
        font_get(&[internal_font, Value::keyword(":height")])
            .expect("internal opened font height")
            .as_int(),
        Some(102)
    );
    assert!(
        fontp(&[public_font, Value::symbol("font-object")])
            .expect("default face font type")
            .is_truthy()
    );
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("default"),
                Value::keyword(":family"),
                Value::make_frame(frame_id.0),
            ],
        )
        .expect("default face family")
        .as_utf8_str(),
        Some("Hack")
    );
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("default"),
                Value::keyword(":height"),
                Value::make_frame(frame_id.0),
            ],
        )
        .expect("default face height")
        .as_int(),
        Some(102)
    );
}

#[test]
fn unresolved_live_default_font_request_preserves_opened_font_and_geometry() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);
    let mut old_face = RuntimeFace::new("default");
    old_face.family = Some(Value::string("Old Mono"));
    old_face.height = Some(FaceHeight::Absolute(110));
    let old_font = build_font_object(&old_face);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.set_known_parameter(FrameParam::Font, Value::string("Old Mono-11"));
        frame.frame_font = Some(old_font);
        frame.font_pixel_size = 15.0;
        frame.char_width = 8.0;
        frame.char_height = 19.0;
    }
    let vector = ensure_frame_lisp_face_vector_by_symbol(
        &mut eval,
        frame_id,
        Value::symbol("default"),
        "default",
        FrameFaceInitial::SelectedBase,
    )
    .expect("default face vector");
    let before = vector.as_vector_data().unwrap().to_vec();
    eval.set_display_host(Box::new(LiveFrameFontDisplayHost { realized: None }));

    // Attested GNU31.1 linux-gtk3: font_load_for_lface retries this string as
    // family "Missing Font-17", size nil, then signals without changing the
    // face or frame. See tmp/dispgh/b60-f1 and font.c:3444-3481/xfaces.c:3691.
    let error = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("font"),
            Value::string("Missing Font-17"),
            Value::make_frame(frame_id.0),
        ],
    )
    .expect_err("an unavailable explicit GUI font must signal");
    let FlowKind::Signal(signal) = error.into_kind() else {
        panic!("expected Font not available signal");
    };
    assert_eq!(signal.symbol_name(), "error");
    assert_eq!(signal.data[0].as_utf8_str(), Some("Font not available"));
    assert!(is_font_spec(&signal.data[1]));
    assert_eq!(
        font_get(&[signal.data[1], Value::keyword("family")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("Missing Font-17")
    );
    assert!(
        font_get(&[signal.data[1], Value::keyword("size")])
            .unwrap()
            .is_nil()
    );
    assert_eq!(
        font_get(&[signal.data[1], Value::keyword("user-spec")])
            .unwrap()
            .as_utf8_str(),
        Some("Missing Font-17")
    );
    assert_eq!(vector.as_vector_data().unwrap(), before.as_slice());

    let frame = eval.frame_manager().get(frame_id).expect("selected frame");
    assert_eq!(frame.frame_font, Some(old_font));
    assert_eq!(
        frame
            .known_parameter(FrameParam::Font)
            .unwrap()
            .as_utf8_str(),
        Some("Old Mono-11")
    );
    assert_eq!(frame.font_pixel_size, 15.0);
    assert_eq!(frame.char_width, 8.0);
    assert_eq!(frame.char_height, 19.0);
}

#[test]
fn opened_live_default_font_request_applies_its_stored_geometry() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);
    let mut face = RuntimeFace::new("default");
    face.family = Some(Value::string("Exact Mono"));
    face.height = Some(FaceHeight::Absolute(170));
    let resolved = resolved_frame_font(
        "Exact Mono",
        "ExactMono-Regular",
        170,
        FontPxProbeResult {
            pixel_size: 23,
            height: 31,
            ascent: 24,
            descent: 7,
            max_width: 14,
            space_width: 12,
            average_width: 13,
        },
    );
    let opened = opened_font_from_resolved_match(
        &face,
        &ResolvedFontMatch {
            font: resolved.font,
            glyph_code: None,
        },
    );

    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("font"),
            opened,
            Value::make_frame(frame_id.0),
        ],
    )
    .expect("set an already-opened frame font");

    let frame = eval.frame_manager().get(frame_id).expect("selected frame");
    // GNU's gui_set_font does not write `font-parameter` itself
    // (src/frame.c:5690); a face-provided font stores nil there
    // (src/xfaces.c:3976-3979). The default face owns the opened font.
    assert_eq!(frame.parameter("font-parameter"), Some(Value::NIL));
    assert_eq!(frame.font_pixel_size, 23.0);
    assert_eq!(frame.char_width, 13.0);
    assert_eq!(frame.char_height, 31.0);
}

#[test]
fn face_font_eval_returns_font_name_on_live_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame");
    frame.window_system = Some(Value::symbol("neo"));
    frame.font_pixel_size = 16.0;
    frame.char_width = 8.0;
    frame.char_height = 16.0;

    // A GUI frame alone cannot supply a realized font. Its host opens a
    // distinct 14px face here, so fabricated 16px frame metrics cannot pass.
    install_font_at_display_host(&mut eval, "Test Mono");
    let result = builtin_face_font(&mut eval, &vec![Value::symbol("default")]).unwrap();
    assert!(result.is_string());
    assert!(result.as_utf8_str().is_some_and(|name| !name.is_empty()));
    let spec = font_spec(&[Value::keyword("name"), result]).unwrap();
    assert_eq!(
        font_get(&[spec, Value::keyword("size")]).unwrap().as_int(),
        Some(14)
    );
    assert_eq!(
        font_get(&[spec, Value::keyword("family")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("Test Mono")
    );
}

#[test]
fn face_font_returns_nil_when_the_host_cannot_realize_the_face() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(LiveFrameFontDisplayHost { realized: None }));
    assert!(
        builtin_face_font(&mut eval, &vec![Value::symbol("default")])
            .unwrap()
            .is_nil()
    );
}

#[test]
fn default_face_font_attribute_stays_unspecified_on_live_tty_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);

    assert!(
        eval.frame_manager()
            .get(frame_id)
            .expect("selected frame")
            .window_system
            .is_none(),
        "test must exercise GNU's TTY lface path"
    );

    let result = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword(":font"),
            Value::make_frame(frame_id.0),
        ],
    )
    .expect("default TTY face font attribute");

    assert_eq!(result.as_bare_symbol_name(), Some("unspecified"));
}

#[test]
fn setting_font_on_a_live_tty_face_is_a_noop() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = Value::make_frame(frame_id.0);

    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword(":font"),
            Value::string("tty"),
            frame,
        ],
    )
    .expect("GNU accepts but ignores :font on a live TTY frame");

    let result = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[Value::symbol("default"), Value::keyword(":font"), frame],
    )
    .expect("default TTY face font attribute");

    assert_eq!(result.as_bare_symbol_name(), Some("unspecified"));
}

#[test]
fn tty_default_face_does_not_expose_transport_font_metadata() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let mut transport_face = RuntimeFace::new("default");
    transport_face.family = Some(Value::string("terminal-cell"));
    let transport_font = build_font_object(&transport_face);

    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected TTY frame")
        .frame_font = Some(transport_font);

    let result = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword(":font"),
            Value::make_frame(frame_id.0),
        ],
    )
    .expect("default TTY face font attribute");

    assert_eq!(
        result.as_bare_symbol_name(),
        Some("unspecified"),
        "GNU realize_tty_face has no realized font; terminal-cell metadata is not a face font"
    );
}

#[test]
fn internal_lisp_face_attribute_values_discrete_boolean_attrs() {
    crate::test_utils::init_test_tracing();
    let result =
        builtin_internal_lisp_face_attribute_values(&[Value::keyword(":underline")]).unwrap();
    let vals = list_to_vec(&result).expect("list");
    assert_eq!(vals, vec![Value::T, Value::NIL]);
}

#[test]
fn internal_lisp_face_attribute_values_non_discrete_attr_is_nil() {
    crate::test_utils::init_test_tracing();
    let result = builtin_internal_lisp_face_attribute_values(&[Value::keyword(":weight")]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_lisp_face_attribute_values_rejects_non_symbol() {
    crate::test_utils::init_test_tracing();
    let result = builtin_internal_lisp_face_attribute_values(&[Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn set_face_attr_alias_domain_matches_gnu_legacy_keywords() {
    assert_eq!(
        SetFaceAttrAlias::from_keyword(":bold"),
        Some(SetFaceAttrAlias::Bold)
    );
    assert_eq!(
        SetFaceAttrAlias::from_keyword(":italic"),
        Some(SetFaceAttrAlias::Italic)
    );
    assert_eq!(SetFaceAttrAlias::Bold.keyword(), ":bold");
    assert_eq!(SetFaceAttrAlias::Italic.keyword(), ":italic");
    assert_eq!(SetFaceAttrAlias::from_keyword(":Bold"), None);
    assert_eq!(SetFaceAttrAlias::from_keyword(":ITALIC"), None);
}

#[test]
fn internal_lisp_face_empty_p_selected_frame_default_is_not_empty() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_lisp_face_empty_p,
        vec![Value::symbol("default")]
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_lisp_face_empty_p_accepts_string_face_name() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_lisp_face_empty_p,
        vec![Value::string("default")]
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_lisp_face_empty_p_defaults_frame_is_empty() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_lisp_face_empty_p,
        vec![Value::symbol("default"), Value::T]
    )
    .unwrap();
    assert!(result.is_truthy());
}

#[test]
fn internal_lisp_face_empty_p_rejects_non_nil_non_t_frame_designator() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_lisp_face_empty_p,
        vec![Value::symbol("default"), Value::fixnum(1)]
    );
    assert!(result.is_err());
    let frame_result = call_font_builtin!(
        builtin_internal_lisp_face_empty_p,
        vec![Value::symbol("default"), Value::mint_frame(1)]
    );
    assert!(frame_result.is_err());
}

#[test]
fn internal_lisp_face_comparators_accept_frame_handles() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::unit_context();
    let buf = eval.edit.buffers.create_buffer("*scratch*");
    let fid = eval.frame_manager_mut().create_frame("F1", 80, 24, buf);
    let frame = Value::make_frame(fid.0);

    let empty_result =
        builtin_internal_lisp_face_empty_p(&mut eval, &[Value::symbol("default"), frame]).unwrap();
    assert!(empty_result.is_nil());

    let equal_result = builtin_internal_lisp_face_equal_p(
        &mut eval,
        &[Value::symbol("default"), Value::symbol("mode-line"), frame],
    )
    .unwrap();
    assert!(equal_result.is_nil());

    // After deletion, GNU `decode_live_frame` (src/xfaces.c:4545,4563) rejects
    // the dead frame with `frame-live-p`.
    assert!(eval.frame_manager_mut().delete_frame(fid).was_deleted());
    assert!(
        builtin_internal_lisp_face_empty_p(&mut eval, &[Value::symbol("default"), frame]).is_err()
    );
    assert!(
        builtin_internal_lisp_face_equal_p(
            &mut eval,
            &[Value::symbol("default"), Value::symbol("mode-line"), frame],
        )
        .is_err()
    );
}

#[test]
fn internal_lisp_face_equal_p_selected_frame_distinguishes_faces() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_lisp_face_equal_p,
        vec![Value::symbol("default"), Value::symbol("mode-line")]
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_lisp_face_equal_p_defaults_frame_treats_faces_as_equal() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_lisp_face_equal_p,
        vec![
            Value::symbol("default"),
            Value::symbol("mode-line"),
            Value::T,
        ]
    )
    .unwrap();
    assert!(result.is_truthy());
}

#[test]
fn internal_lisp_face_equal_p_accepts_string_face_names() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_lisp_face_equal_p,
        vec![Value::string("default"), Value::string("default")]
    )
    .unwrap();
    assert!(result.is_truthy());
}

#[test]
fn internal_merge_in_global_face_rejects_non_frame_designator() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(
        builtin_internal_merge_in_global_face,
        vec![Value::symbol("default"), Value::NIL]
    );
    assert!(result.is_err());
    let frame_handle_result = call_font_builtin!(
        builtin_internal_merge_in_global_face,
        vec![Value::symbol("default"), Value::mint_frame(1)]
    );
    assert!(frame_handle_result.is_err());
}

#[test]
fn internal_merge_in_global_face_copies_defaults_into_selected_face() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_merge_face_unit_test";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame =
        Value::make_frame(crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0);
    let _ = builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let _ = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword("foreground"),
            Value::string("white"),
            Value::T,
        ],
    )
    .unwrap();
    let merged =
        builtin_internal_merge_in_global_face(&mut eval, &[Value::symbol(face_name), frame])
            .unwrap();
    assert!(merged.is_nil());
    let got = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[Value::symbol(face_name), Value::keyword(":foreground")],
    )
    .unwrap();
    assert_eq!(got.as_utf8_str(), Some("white"));
}

fn uninterned_symbol(name: &str) -> Value {
    let id = neovm_value::intern::make_uninterned_symbol_with_name_value(Value::string(name));
    Value::from_sym_id(id)
}

#[test]
fn internal_merge_in_global_face_keeps_uninterned_ignore_defface() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_merge_uninterned_ignore";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = Value::make_frame(frame_id.0);
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let uninterned = uninterned_symbol(":ignore-defface");
    assert_ne!(uninterned.bits(), Value::symbol(":ignore-defface").bits());
    assert_eq!(uninterned.as_bare_symbol_name(), Some(":ignore-defface"));
    // The setter rejects this value for :foreground (CHECK_STRING). Merge
    // still has to EQ the object already stored in the global vector.
    let global = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    set_lisp_face_vector_attr(global, LFaceAttr::Foreground, uninterned);
    builtin_internal_merge_in_global_face(&mut eval, &[Value::symbol(face_name), frame]).unwrap();
    let local = lookup_frame_lisp_face_vector(&eval, frame_id, face_name).expect("local vector");
    assert_eq!(
        lisp_face_vector_attr(local, LFaceAttr::Foreground),
        Some(uninterned),
        "GNU EQ does not treat an uninterned :ignore-defface as QCignore_defface"
    );
}

#[test]
fn internal_merge_in_global_face_copies_uninterned_unspecified() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_merge_uninterned_unspecified";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = Value::make_frame(frame_id.0);
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let uninterned = uninterned_symbol("unspecified");
    assert_ne!(uninterned.bits(), Value::symbol("unspecified").bits());
    let global = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    set_lisp_face_vector_attr(global, LFaceAttr::Foreground, uninterned);
    builtin_internal_merge_in_global_face(&mut eval, &[Value::symbol(face_name), frame]).unwrap();
    let local = lookup_frame_lisp_face_vector(&eval, frame_id, face_name).expect("local vector");
    assert_eq!(
        lisp_face_vector_attr(local, LFaceAttr::Foreground),
        Some(uninterned),
        "GNU EQ copies an uninterned symbol named unspecified"
    );
}

#[test]
fn internal_set_lisp_face_attribute_keeps_uninterned_unspecified_in_defaults() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_set_uninterned_unspecified";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let uninterned = uninterned_symbol("unspecified");
    // xfaces.c:3262 rewrites only EQ(value, Qunspecified). An uninterned
    // symbol is then an ordinary :foreground and hits CHECK_STRING (3564-3571).
    let set = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":foreground"),
            uninterned,
            Value::T,
        ],
    )
    .kinded();
    let Err(FlowKind::Signal(signal)) = set else {
        panic!("an uninterned symbol named unspecified is not Qunspecified");
    };
    assert_eq!(signal.symbol_name(), "wrong-type-argument");
    assert_eq!(
        signal
            .data
            .first()
            .and_then(|value| value.as_bare_symbol_name()),
        Some("stringp")
    );
    let global = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    assert_eq!(
        lisp_face_vector_attr(global, LFaceAttr::Foreground)
            .and_then(|value| value.as_bare_symbol_name()),
        Some("unspecified"),
        "the failed set must not store :ignore-defface"
    );
    assert_ne!(
        lisp_face_vector_attr(global, LFaceAttr::Foreground),
        Some(Value::symbol(":ignore-defface"))
    );
}

#[test]
fn internal_set_lisp_face_attribute_rejects_uninterned_ignore_defface_family() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_set_uninterned_ignore_family";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let interned = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":family"),
            Value::symbol(":ignore-defface"),
            Value::T,
        ],
    );
    assert!(
        interned.is_ok(),
        "interned :ignore-defface stays a sentinel"
    );

    let uninterned = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":family"),
            uninterned_symbol(":ignore-defface"),
            Value::T,
        ],
    )
    .kinded();
    let Err(FlowKind::Signal(signal)) = uninterned else {
        panic!("an uninterned :ignore-defface is not IGNORE_DEFFACE_P");
    };
    assert_eq!(signal.symbol_name(), "wrong-type-argument");
}

#[test]
fn internal_get_lisp_face_attribute_returns_uninterned_ignore_defface() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_get_uninterned_ignore";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let uninterned = uninterned_symbol(":ignore-defface");
    let global = builtin_internal_lisp_face_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    set_lisp_face_vector_attr(global, LFaceAttr::Foreground, uninterned);
    let got = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":foreground"),
            Value::T,
        ],
    )
    .unwrap();
    assert_eq!(
        got, uninterned,
        "GNU xfaces.c:4288 returns an uninterned :ignore-defface unchanged"
    );
    assert_ne!(got, Value::symbol("unspecified"));

    set_lisp_face_vector_attr(
        global,
        LFaceAttr::Foreground,
        Value::symbol(":ignore-defface"),
    );
    let presented = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":foreground"),
            Value::T,
        ],
    )
    .unwrap();
    assert_eq!(presented, Value::symbol("unspecified"));
}

#[test]
fn face_attribute_relative_p_uninterned_sentinels_are_not_relative() {
    crate::test_utils::init_test_tracing();
    let mode = neovm_value::tagged::SymbolMode::Bare;
    let interned = face_attribute_relative_p(
        Value::keyword("weight"),
        Value::symbol(":ignore-defface"),
        mode,
    );
    assert!(interned.is_truthy());

    let uninterned_unspecified = face_attribute_relative_p(
        Value::keyword("weight"),
        uninterned_symbol("unspecified"),
        mode,
    );
    assert!(
        uninterned_unspecified.is_nil(),
        "an uninterned unspecified is not Qunspecified"
    );
    let uninterned_ignore = face_attribute_relative_p(
        Value::keyword("weight"),
        uninterned_symbol(":ignore-defface"),
        mode,
    );
    assert!(uninterned_ignore.is_nil());
    // GNU EQ is only QCignore_defface and QCheight (xfaces.c:4206-4208).
    let bare_ignore = face_attribute_relative_p(
        Value::keyword("weight"),
        Value::symbol("ignore-defface"),
        mode,
    );
    assert!(bare_ignore.is_nil());
    let bare_height =
        face_attribute_relative_p(Value::symbol("height"), Value::make_float(1.5), mode);
    assert!(bare_height.is_nil());
}

#[test]
fn merge_face_attribute_keeps_uninterned_unspecified() {
    crate::test_utils::init_test_tracing();
    let uninterned = uninterned_symbol("unspecified");
    let merged = merge_face_attribute(
        None,
        Value::keyword("foreground"),
        uninterned,
        Value::string("blue"),
    );
    assert_eq!(
        merged, uninterned,
        "GNU xfaces.c:4221 does not treat an uninterned unspecified as Qunspecified"
    );
}

#[test]
fn internal_lisp_face_empty_p_rejects_uninterned_unspecified() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_empty_uninterned_unspecified";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    // FRAME t rewrites Qunspecified to :ignore-defface, which is already
    // enough to make empty-p nil. Use the selected-frame domain, where
    // unspecified stays Qunspecified, and drop any absolute defaults first.
    clear_face_overrides(face_name, false);
    clear_face_overrides(face_name, true);
    let uninterned = uninterned_symbol("unspecified");
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":weight"),
            uninterned,
        ],
    )
    .expect("uninterned unspecified is a weight name, not Qunspecified");
    let empty = builtin_internal_lisp_face_empty_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    assert!(
        empty.is_nil(),
        "GNU xfaces.c:4568 UNSPECIFIEDP does not match an uninterned symbol"
    );
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":weight"),
            Value::symbol("unspecified"),
        ],
    )
    .expect("interned unspecified clears the weight");
    let cleared =
        builtin_internal_lisp_face_empty_p(&mut eval, &[Value::symbol(face_name)]).unwrap();
    assert!(
        cleared.is_truthy(),
        "the face is empty once weight is Qunspecified"
    );
}

#[test]
fn face_font_treats_uninterned_normal_as_bold() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_face_font_uninterned_normal";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            Value::keyword(":weight"),
            uninterned_symbol("normal"),
            Value::T,
        ],
    )
    .expect("uninterned normal is a valid weight name");
    let font = builtin_face_font(&mut eval, &[Value::symbol(face_name), Value::T]).unwrap();
    assert_eq!(
        font,
        Value::list(vec![Value::symbol("bold")]),
        "GNU xfaces.c:4440 EQ(Qnormal) does not match an uninterned symbol"
    );
}

#[test]
fn underline_rejects_uninterned_foreground_color() {
    crate::test_utils::init_test_tracing();
    let interned = Value::list(vec![
        Value::keyword("color"),
        Value::symbol("foreground-color"),
    ]);
    assert!(valid_face_underline_value(
        interned,
        neovm_value::tagged::SymbolMode::Bare
    ));
    let uninterned = Value::list(vec![
        Value::keyword("color"),
        uninterned_symbol("foreground-color"),
    ]);
    assert!(
        !valid_face_underline_value(uninterned, neovm_value::tagged::SymbolMode::Bare),
        "GNU xfaces.c:3403-3405 EQ(Qforeground_color) rejects a same-named uninterned symbol"
    );
}

#[test]
fn face_attribute_relative_p_honors_symbols_with_pos() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    // The display unit runtime stubs the Lisp subr. This calls the function
    // that subr passes `Context::symbol_mode` into. GNU EQ (lisp.h) strips a
    // symbol-with-pos only while `symbols-with-pos-enabled` is on.
    // SAFETY: this test owns the Context's World on this thread and only
    // allocates through the heap view.
    let positioned = unsafe { eval.tagged_heap_mut() }
        .alloc_symbol_with_pos(Value::symbol("unspecified"), Value::fixnum(3));
    let attr = Value::keyword("weight");
    let off = face_attribute_relative_p(attr, positioned, neovm_value::tagged::SymbolMode::Bare);
    assert!(off.is_nil(), "bare EQ does not strip a symbol-with-pos");
    let on = face_attribute_relative_p(
        attr,
        positioned,
        neovm_value::tagged::SymbolMode::Positioned,
    );
    assert!(
        on.is_t(),
        "GNU xfaces.c:4206 EQ(Qunspecified) honors symbols-with-pos-enabled"
    );
}

#[test]
fn set_lisp_face_attribute_rejects_uninterned_attribute_keyword() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_uninterned_attr_keyword";
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name)]).unwrap();
    let set = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol(face_name),
            uninterned_symbol(":weight"),
            Value::symbol("bold"),
            Value::T,
        ],
    )
    .kinded();
    let Err(FlowKind::Signal(signal)) = set else {
        panic!("an uninterned :weight is not QCweight");
    };
    let text = signal
        .data
        .first()
        .and_then(|value| value.as_utf8_str())
        .unwrap_or("");
    assert!(text.contains("Invalid face attribute name"), "got {text}");
}

#[test]
fn internal_lisp_face_helpers_accept_frame_handles() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame =
        Value::make_frame(crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0);

    let descriptor =
        builtin_internal_lisp_face_p(&mut eval, &[Value::symbol("default"), frame]).unwrap();
    assert!(descriptor.is_vector());

    let face_name = "__neovm_face_frame_handle_unit_test";
    let made =
        builtin_internal_make_lisp_face(&mut eval, &[Value::symbol(face_name), frame]).unwrap();
    assert!(made.is_vector());

    let copied = builtin_internal_copy_lisp_face(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::symbol(face_name),
            frame,
            Value::NIL,
        ],
    )
    .unwrap();
    assert_eq!(copied.as_bare_symbol_name(), Some(face_name));

    let set = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("foreground"),
            Value::string("red"),
            frame,
        ],
    )
    .unwrap();
    assert_eq!(set, Value::symbol("default"));

    let got = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword(":foreground"),
            frame,
        ],
    )
    .unwrap();
    assert_eq!(got.as_utf8_str(), Some("red"));
}

#[test]
fn face_attribute_relative_p_height_non_fixnum_is_relative() {
    crate::test_utils::init_test_tracing();
    let result = face_attribute_relative_p(
        Value::keyword("height"),
        Value::NIL,
        neovm_value::tagged::SymbolMode::Bare,
    );
    assert!(result.is_truthy());
}

#[test]
fn face_attribute_relative_p_height_fixnum_is_not_relative() {
    crate::test_utils::init_test_tracing();
    let result = face_attribute_relative_p(
        Value::keyword("height"),
        Value::fixnum(1),
        neovm_value::tagged::SymbolMode::Bare,
    );
    assert!(result.is_nil());
}

#[test]
fn face_attribute_relative_p_non_height_attribute_is_nil() {
    crate::test_utils::init_test_tracing();
    let result = face_attribute_relative_p(
        Value::keyword("weight"),
        Value::symbol("foo"),
        neovm_value::tagged::SymbolMode::Bare,
    );
    assert!(result.is_nil());
}

#[test]
fn face_attribute_relative_p_unspecified_is_relative() {
    crate::test_utils::init_test_tracing();
    let result = face_attribute_relative_p(
        Value::keyword("weight"),
        Value::symbol("unspecified"),
        neovm_value::tagged::SymbolMode::Bare,
    );
    assert!(result.is_truthy());
}

#[test]
fn merge_face_attribute_non_unspecified() {
    crate::test_utils::init_test_tracing();
    let result = merge_face_attribute(
        None,
        Value::keyword("foreground"),
        Value::string("red"),
        Value::string("blue"),
    );
    assert_eq!(result.as_utf8_str(), Some("red"));
}

#[test]
fn merge_face_attribute_unspecified() {
    crate::test_utils::init_test_tracing();
    let result = merge_face_attribute(
        None,
        Value::keyword("foreground"),
        Value::symbol("unspecified"),
        Value::string("blue"),
    );
    assert_eq!(result.as_utf8_str(), Some("blue"));
}

#[test]
fn merge_face_attribute_height_relative_over_absolute() {
    crate::test_utils::init_test_tracing();
    let result = merge_face_attribute(
        None,
        Value::keyword("height"),
        Value::make_float(1.5),
        Value::fixnum(120),
    );
    assert_eq!(result, Value::fixnum(180));
}

#[test]
fn merge_face_attribute_height_relative_over_relative() {
    crate::test_utils::init_test_tracing();
    let result = merge_face_attribute(
        None,
        Value::keyword("height"),
        Value::make_float(1.5),
        Value::make_float(1.2),
    );
    match result.kind() {
        ValueKind::Float => {
            let value = result.as_float().unwrap();
            assert!((value - 1.8).abs() < 1e-9);
        }
        other => panic!("expected float result, got {other:?}"),
    }
}

#[test]
fn merge_face_attribute_height_calls_function_height_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());

    let result = merge_face_attribute(
        Some(&mut eval),
        Value::keyword("height"),
        Value::symbol("1-"),
        Value::fixnum(120),
    );
    assert_eq!(result, Value::fixnum(119));
}

#[test]
fn face_list_orders_default_last_and_includes_dynamic_faces() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol("__neovm_face_list_dynamic")])
        .expect("create dynamic face");

    let result = builtin_face_list(&[]).unwrap();
    let faces = list_to_vec(&result).unwrap();
    let names: Vec<&str> = faces
        .iter()
        .filter_map(|v| v.as_bare_symbol_name())
        .collect();
    assert!(names.contains(&"default"));
    assert!(names.contains(&"bold"));
    assert!(names.contains(&"cursor"));
    assert!(names.contains(&"mode-line"));
    assert!(names.contains(&"tool-bar"));
    assert!(names.contains(&"tab-bar"));
    assert!(names.contains(&"tab-line"));
    assert!(names.contains(&"__neovm_face_list_dynamic"));
    assert_eq!(names.last().copied(), Some("default"));
}

#[test]
fn color_defined_p_known_and_unknown() {
    crate::test_utils::init_test_tracing();
    let result = builtin_color_defined_p(&[Value::string("red")]).unwrap();
    assert!(result.is_truthy());

    let missing = builtin_color_defined_p(&[Value::string("anything")]).unwrap();
    assert!(missing.is_nil());

    let invalid_hex = builtin_color_defined_p(&[Value::string("#ggg")]).unwrap();
    assert!(invalid_hex.is_nil());

    let non_string = builtin_color_defined_p(&[Value::fixnum(1)]).unwrap();
    assert!(non_string.is_nil());
}

#[test]
fn color_queries_validate_optional_device_arg() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    assert!(builtin_color_defined_p(&[Value::string("red"), Value::fixnum(1)]).is_err());
    assert!(builtin_color_values(&[Value::string("red"), Value::fixnum(1)]).is_err());
    assert!(builtin_defined_colors(&[Value::fixnum(1)]).is_err());
    assert!(builtin_color_defined_p(&[Value::string("red"), Value::mint_frame(1)]).is_err());
    assert!(builtin_color_values(&[Value::string("red"), Value::mint_frame(1)]).is_err());
    assert!(builtin_defined_colors(&[Value::mint_frame(1)]).is_err());
    assert!(
        builtin_color_defined_p(&[Value::string("red"), Value::mint_frame(FRAME_ID_BASE)]).is_ok()
    );
    assert!(
        builtin_color_values(&[Value::string("red"), Value::mint_frame(FRAME_ID_BASE)]).is_ok()
    );
    assert!(builtin_defined_colors(&[Value::mint_frame(FRAME_ID_BASE)]).is_ok());
}

#[test]
fn color_values_named_black() {
    crate::test_utils::init_test_tracing();
    let result = builtin_color_values(&[Value::string("black")]).unwrap();
    let rgb = list_to_vec(&result).unwrap();
    assert_eq!(rgb.len(), 3);
    assert_eq!(rgb[0].as_int(), Some(0));
    assert_eq!(rgb[1].as_int(), Some(0));
    assert_eq!(rgb[2].as_int(), Some(0));
}

#[test]
fn color_values_named_white() {
    crate::test_utils::init_test_tracing();
    let result = builtin_color_values(&[Value::string("white")]).unwrap();
    let rgb = list_to_vec(&result).unwrap();
    assert_eq!(rgb[0].as_int(), Some(65535));
    assert_eq!(rgb[1].as_int(), Some(65535));
    assert_eq!(rgb[2].as_int(), Some(65535));
}

#[test]
fn color_values_hex_rrggbb() {
    crate::test_utils::init_test_tracing();
    // Hex colors are approximated to terminal palette colors in batch mode.
    let result = builtin_color_values(&[Value::string("#FF0000")]).unwrap();
    let rgb = list_to_vec(&result).unwrap();
    assert_eq!(rgb[0].as_int(), Some(65535));
    assert_eq!(rgb[1].as_int(), Some(0));
    assert_eq!(rgb[2].as_int(), Some(0));
}

#[test]
fn color_values_hex_short() {
    crate::test_utils::init_test_tracing();
    // #F00 resolves and approximates to red.
    let result = builtin_color_values(&[Value::string("#F00")]).unwrap();
    let rgb = list_to_vec(&result).unwrap();
    assert_eq!(rgb[0].as_int(), Some(65535));
    assert_eq!(rgb[1].as_int(), Some(0));
    assert_eq!(rgb[2].as_int(), Some(0));
}

#[test]
fn color_values_hex_12digit() {
    crate::test_utils::init_test_tracing();
    // 12-digit hex resolves and approximates to red.
    let result = builtin_color_values(&[Value::string("#FFFF00000000")]).unwrap();
    let rgb = list_to_vec(&result).unwrap();
    assert_eq!(rgb[0].as_int(), Some(65535));
    assert_eq!(rgb[1].as_int(), Some(0));
    assert_eq!(rgb[2].as_int(), Some(0));
}

#[test]
fn color_values_unknown_returns_nil() {
    crate::test_utils::init_test_tracing();
    let result = builtin_color_values(&[Value::string("nonexistent-color")]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn color_values_wrong_type_returns_nil() {
    crate::test_utils::init_test_tracing();
    let result = builtin_color_values(&[Value::fixnum(42)]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn defined_colors_returns_list() {
    crate::test_utils::init_test_tracing();
    let result = builtin_defined_colors(&[]).unwrap();
    assert!(result.is_list());
    assert!(!result.is_nil());
    let colors = list_to_vec(&result).expect("defined-colors list");
    assert_eq!(colors.len(), 8);
    assert_eq!(colors[0].as_utf8_str(), Some("black"));
    assert_eq!(colors[7].as_utf8_str(), Some("white"));
}

#[test]
fn face_id_rejects_non_symbol_faces() {
    crate::test_utils::init_test_tracing();
    let result = builtin_face_id(&[Value::symbol("default")]).unwrap();
    assert_eq!(result.as_int(), Some(0));
}

#[test]
fn face_id_known_faces_use_oracle_ids() {
    crate::test_utils::init_test_tracing();
    // GNU's NS build preloads `ns-working-text-face' after `buff-menu'.
    let ns_faces = i64::from(cfg!(target_os = "macos"));
    let faces = [
        ("default", 0),
        ("bold", 1),
        ("italic", 2),
        ("bold-italic", 3),
        ("mode-line", 25),
        ("mode-line-active", 26),
        ("mode-line-inactive", 27),
        ("header-line", 31),
        ("header-line-active", 33),
        ("header-line-inactive", 34),
        ("margin", 42),
        ("fringe", 43),
        ("scroll-bar", 44),
        ("cursor", 46),
        ("tool-bar", 48),
        ("tab-line", 50),
        ("tab-line-active", 51),
        ("tab-line-inactive", 52),
        ("menu", 53),
        ("buffer-menu-buffer", 126),
        #[cfg(target_os = "macos")]
        ("ns-working-text-face", 127),
        ("elisp-symbol-at-mouse", 127 + ns_faces),
        ("tooltip", 185 + ns_faces),
    ];
    for (face, id) in faces {
        let value = builtin_face_id(&[Value::symbol(face)]).unwrap();
        assert_eq!(value.as_int(), Some(id), "face-id mismatch for {face}");
    }
    assert_eq!(FIRST_DYNAMIC_FACE_ID, 186 + ns_faces);
}

#[test]
fn gnu_bootstrap_lisp_face_ids_round_trip_names() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        GNU_BOOTSTRAP_LISP_FACES.len(),
        FIRST_DYNAMIC_FACE_ID as usize
    );
    for (expected_id, face) in GNU_BOOTSTRAP_LISP_FACES.iter().copied().enumerate() {
        assert_eq!(face.id(), expected_id as i64);
        assert_eq!(known_face_id(face.name()), Some(expected_id as i64));
    }
    assert_eq!(known_face_id("isearch-group-1"), Some(114));
    assert_eq!(known_face_id("isearch-group-2"), Some(115));
    assert_eq!(known_face_id("unknown-face"), None);
}

#[test]
fn face_id_accepts_optional_frame_argument() {
    crate::test_utils::init_test_tracing();
    let result = builtin_face_id(&[Value::symbol("default"), Value::NIL]).unwrap();
    assert_eq!(result.as_int(), Some(0));
}

#[test]
fn face_id_assigns_dynamic_id_for_created_faces() {
    crate::test_utils::init_test_tracing();
    let face_name = "__neovm_face_id_dynamic_unit_test";
    let _ = call_font_builtin!(
        builtin_internal_make_lisp_face,
        vec![Value::symbol(face_name)]
    )
    .unwrap();
    let first = builtin_face_id(&[Value::symbol(face_name)]).unwrap();
    let second = builtin_face_id(&[Value::symbol(face_name)]).unwrap();
    assert_eq!(first, second);
}

#[test]
fn face_id_rejects_invalid_face() {
    crate::test_utils::init_test_tracing();
    let _unit = crate::test_utils::unit_context();
    let result = builtin_face_id(&[Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn internal_get_lisp_face_attribute_eval_reads_live_face_table() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    // internal-get-lisp-face-attribute reads the live LISP face table (not the
    // realized runtime face, dropped in a604c3a19), so a background written
    // through the Lisp face path must be reflected immediately on read-back.
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("mode-line"),
            Value::keyword(":background"),
            Value::string("grey75"),
            Value::T,
        ],
    )
    .expect("set live mode-line background");

    let value = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("mode-line"),
            Value::keyword(":background"),
            Value::T,
        ],
    )
    .expect("live face attribute");

    assert_eq!(value, Value::string("grey75"));
}

#[test]
fn internal_merge_in_global_face_updates_frame_spec_without_runtime_realization() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let face = Value::symbol("__neovm_internal_merge_global_face_eval");
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;

    builtin_internal_make_lisp_face(&mut eval, &[face])
        .expect("create dynamic face in live face table");
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            face,
            Value::keyword(":background"),
            Value::string("grey85"),
            Value::T,
        ],
    )
    .expect("set defaults background");
    builtin_internal_merge_in_global_face(&mut eval, &[face, Value::make_frame(frame_id)])
        .expect("merge defaults into selected live face");

    assert_eq!(
        eval.face_table()
            .resolve("__neovm_internal_merge_global_face_eval")
            .background,
        None,
        "merging Lisp defaults must not eagerly mutate redisplay's derived table",
    );

    let value = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[face, Value::keyword(":background"), Value::NIL],
    )
    .expect("read merged live background");

    assert_eq!(value, Value::string("grey85"));
}

/// GNU `internal_merge_in_global_face` publishes the default face's string
/// colors back to a window-system frame's parameters (xfaces.c:4398-4412).
/// That is how a graphical frame created after early-init inherits the dark
/// default face instead of keeping the toolkit's white/light seed.
#[test]
fn internal_merge_in_global_face_publishes_default_colors_to_a_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.install_gnu_gui_default_parameters();
    }

    // Early-init runs while only the terminal frame exists, so its default
    // face colors live in the new-frame defaults. FRAME=t keeps them out of
    // live-frame publication and isolates the merge under test.
    for (attribute, value) in [(":foreground", "white"), (":background", "black")] {
        builtin_internal_set_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("default"),
                Value::keyword(attribute),
                Value::string(value),
                Value::T,
            ],
        )
        .expect("set default new-frame attribute");
    }

    builtin_internal_merge_in_global_face(
        &mut eval,
        &[Value::symbol("default"), Value::make_frame(frame_id.0)],
    )
    .expect("merge default face into gui frame");

    let frame = eval.frame_manager().get(frame_id).expect("live frame");
    assert_eq!(
        frame.known_parameter(FrameParam::ForegroundColor),
        Some(Value::string("white"))
    );
    assert_eq!(
        frame.known_parameter(FrameParam::BackgroundColor),
        Some(Value::string("black"))
    );
}

#[test]
fn runtime_face_sync_uses_frame_lisp_face_vector_as_source_of_truth() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let vector = ensure_frame_lisp_face_vector(
        &mut eval,
        frame_id,
        "default",
        FrameFaceInitial::SelectedBase,
    )
    .expect("default frame face vector");

    set_lisp_face_vector_attr(
        vector,
        crate::face::LFaceAttr::Foreground,
        Value::string("#bbc2cf"),
    );
    set_lisp_face_vector_attr(
        vector,
        crate::face::LFaceAttr::Background,
        Value::string("#282c34"),
    );
    eval.set_face_attribute(
        "default",
        crate::face::LFaceAttr::Foreground,
        FaceAttrValue::Color(Color::rgb(255, 255, 255)),
    );
    eval.set_face_attribute(
        "default",
        crate::face::LFaceAttr::Background,
        FaceAttrValue::Color(Color::rgb(255, 255, 255)),
    );

    sync_runtime_face_table_from_frame_lisp_faces(&mut eval, frame_id);

    let face = eval.face_table().resolve("default");
    assert_eq!(face.foreground, Color::from_hex("#bbc2cf"));
    assert_eq!(face.background, Color::from_hex("#282c34"));
}

#[test]
fn runtime_face_sync_realizes_default_colors_from_frame_parameters() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let vector = ensure_frame_lisp_face_vector(
        &mut eval,
        frame_id,
        "default",
        FrameFaceInitial::SelectedBase,
    )
    .expect("default frame face vector");
    set_lisp_face_vector_attr(
        vector,
        crate::face::LFaceAttr::Foreground,
        Value::string("unspecified-fg"),
    );
    set_lisp_face_vector_attr(
        vector,
        crate::face::LFaceAttr::Background,
        Value::string("unspecified-bg"),
    );
    let frame = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame");
    frame.set_known_parameter(FrameParam::ForegroundColor, Value::string("#51afef"));
    frame.set_known_parameter(FrameParam::BackgroundColor, Value::string("#1d2026"));

    sync_runtime_face_table_from_frame_lisp_faces(&mut eval, frame_id);

    let face = eval.face_table().resolve("default");
    assert_eq!(face.foreground, Color::from_hex("#51afef"));
    assert_eq!(face.background, Color::from_hex("#1d2026"));
}

#[test]
fn redisplay_face_preparation_reuses_generation_until_a_lisp_face_changes() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame = Value::make_frame(frame_id.0);

    assert!(
        eval.sync_runtime_faces_for_frame(frame_id),
        "the first redisplay preparation must materialize the frame's faces",
    );
    assert!(
        !eval.sync_runtime_faces_for_frame(frame_id),
        "an unchanged face generation must reuse the derived runtime table",
    );

    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("mode-line"),
            Value::keyword(":foreground"),
            Value::string("#c678dd"),
            frame,
        ],
    )
    .unwrap();

    assert!(
        eval.sync_runtime_faces_for_frame(frame_id),
        "a Lisp face mutation must invalidate redisplay's derived table",
    );
    assert_eq!(
        eval.face_table().resolve("mode-line").foreground,
        Color::from_hex("#c678dd"),
    );
}

#[test]
fn internal_get_lisp_face_attribute_eval_prefers_explicit_lisp_face_values() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let face = Value::symbol("__neovm_internal_get_lisp_face_attribute_eval_prefers_lisp");

    builtin_internal_make_lisp_face(&mut eval, &[face])
        .expect("create dynamic face in live face table");
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            face,
            Value::keyword(":foreground"),
            Value::string("red"),
            Value::NIL,
        ],
    )
    .expect("set selected foreground");

    let value = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[face, Value::keyword(":foreground"), Value::NIL],
    )
    .expect("read selected foreground");

    assert_eq!(value, Value::string("red"));
}

#[test]
fn internal_face_x_get_resource_returns_nil_for_string_args() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::unit_context();
    let result = builtin_internal_face_x_get_resource(
        &mut ev,
        &[Value::string("font"), Value::string("Font"), Value::NIL],
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_face_x_get_resource_validates_string_args_and_arity() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::unit_context();
    assert!(builtin_internal_face_x_get_resource(&mut ev, &[]).is_err());
    assert!(builtin_internal_face_x_get_resource(&mut ev, &[Value::NIL]).is_err());
    assert!(
        builtin_internal_face_x_get_resource(&mut ev, &[Value::NIL, Value::string("Font")])
            .is_err()
    );
    assert!(
        builtin_internal_face_x_get_resource(&mut ev, &[Value::string("font"), Value::NIL])
            .is_err()
    );
}

#[test]
fn internal_set_font_selection_order_accepts_valid_order() {
    crate::test_utils::init_test_tracing();
    let result = builtin_internal_set_font_selection_order(&[Value::list(vec![
        Value::keyword(":width"),
        Value::keyword(":height"),
        Value::keyword(":weight"),
        Value::keyword(":slant"),
    ])])
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_set_font_selection_order_rejects_invalid_order() {
    crate::test_utils::init_test_tracing();
    let result =
        builtin_internal_set_font_selection_order(&[Value::list(vec![Value::symbol("x")])]);
    assert!(result.is_err());
}

#[test]
fn internal_set_alternative_font_family_alist_returns_converted_list() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result =
        builtin_internal_set_alternative_font_family_alist(&mut eval, &[Value::NIL]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_set_alternative_font_family_alist_converts_strings_to_symbols() {
    crate::test_utils::init_test_tracing();
    // The result lives in this context's heap; it must outlive every read.
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let input = Value::list(vec![Value::list(vec![
        Value::string("Foo"),
        Value::string("Bar"),
    ])]);
    let result = builtin_internal_set_alternative_font_family_alist(&mut eval, &[input]).unwrap();
    let outer = list_to_vec(&result).expect("outer list");
    let inner = list_to_vec(&outer[0]).expect("inner list");
    assert_eq!(inner[0].as_bare_symbol_name(), Some("Foo"));
    assert_eq!(inner[1].as_bare_symbol_name(), Some("Bar"));
}

#[test]
fn internal_set_alternative_font_family_alist_accepts_raw_unibyte_strings() {
    crate::test_utils::init_test_tracing();
    // The result lives in this context's heap; it must outlive every read.
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let raw = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF,
    ]));
    let expected = neovm_eval::emacs_core::builtins::lisp_string_to_runtime_string(raw);
    let input = Value::list(vec![Value::list(vec![raw])]);
    let result = builtin_internal_set_alternative_font_family_alist(&mut eval, &[input]).unwrap();
    let outer = list_to_vec(&result).expect("outer list");
    let inner = list_to_vec(&outer[0]).expect("inner list");
    // Issue #131: the family is interned faithfully, so its symbol name keeps the
    // raw byte (0xFF) instead of the PUA-sentinel storage form.
    let neovm_value::value::ValueKind::Symbol(sym_id) = inner[0].kind() else {
        panic!("expected interned symbol");
    };
    assert_eq!(
        neovm_value::intern::resolve_sym_lisp_string(sym_id).as_bytes(),
        &[0xFF]
    );
    assert_eq!(alternative_font_families(&expected), vec![expected]);
}

#[test]
fn internal_set_alternative_font_family_alist_updates_family_lookup_order() {
    crate::test_utils::init_test_tracing();
    let input = Value::list(vec![Value::list(vec![
        Value::string("Noto Sans Mono"),
        Value::string("Noto Sans Mono CJK SC"),
        Value::string("Sarasa Gothic CL"),
    ])]);
    builtin_internal_set_alternative_font_family_alist(
        &mut neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime()),
        &[input],
    )
    .unwrap();

    assert_eq!(
        alternative_font_families("noto sans mono"),
        vec![
            "Noto Sans Mono".to_string(),
            "Noto Sans Mono CJK SC".to_string(),
            "Sarasa Gothic CL".to_string(),
        ]
    );
    assert_eq!(
        alternative_font_families("Noto Sans Mono"),
        vec![
            "Noto Sans Mono".to_string(),
            "Noto Sans Mono CJK SC".to_string(),
            "Sarasa Gothic CL".to_string(),
        ]
    );
}

#[test]
fn internal_set_alternative_font_registry_alist_returns_nil_or_value() {
    crate::test_utils::init_test_tracing();
    let result = builtin_internal_set_alternative_font_registry_alist(&[Value::NIL]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_set_alternative_font_registry_alist_downcases_values() {
    crate::test_utils::init_test_tracing();
    let input = Value::list(vec![Value::list(vec![
        Value::string("ISO10646-1"),
        Value::string("GB18030.2000-1"),
    ])]);
    let result = builtin_internal_set_alternative_font_registry_alist(&[input]).unwrap();
    let outer = list_to_vec(&result).expect("outer list");
    let inner = list_to_vec(&outer[0]).expect("inner list");
    assert_eq!(
        inner[0].as_runtime_string_owned().as_deref(),
        Some("iso10646-1")
    );
    assert_eq!(
        inner[1].as_runtime_string_owned().as_deref(),
        Some("gb18030.2000-1")
    );
    // B15-1: assert the production store the builtin wrote, not the deleted
    // test-only lookup model.
    let state = crate::emacs_core::font::alternative_font_registry_alist_snapshot_for_test();
    assert_eq!(state.len(), 1, "one registry entry is stored");
    assert_eq!(
        neovm_value::emacs_char::to_utf8_lossy(state[0].0.as_bytes()),
        "iso10646-1"
    );
    let aliases: Vec<String> = state[0]
        .1
        .iter()
        .map(|alias| neovm_value::emacs_char::to_utf8_lossy(alias.as_bytes()))
        .collect();
    // The production store keeps the primary spelling beside the aliases.
    assert_eq!(
        aliases,
        vec!["iso10646-1".to_string(), "gb18030.2000-1".to_string()]
    );
}

#[test]
fn internal_set_alternative_font_registry_alist_accepts_raw_unibyte_strings() {
    crate::test_utils::init_test_tracing();
    let raw = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF, b'A',
    ]));
    let expected =
        neovm_eval::emacs_core::builtins::lisp_string_to_runtime_string(Value::heap_string(
            neovm_value::heap_types::LispString::from_unibyte(vec![0xFF, b'a']),
        ));
    let input = Value::list(vec![Value::list(vec![raw])]);
    let result = builtin_internal_set_alternative_font_registry_alist(&[input]).unwrap();
    let outer = list_to_vec(&result).expect("outer list");
    let inner = list_to_vec(&outer[0]).expect("inner list");
    // Raw unibyte [0xFF, 'A'] is downcased byte-faithfully to unibyte [0xFF, 'a'].
    assert_eq!(
        inner[0].as_lisp_string(),
        Some(&neovm_value::heap_types::LispString::from_unibyte(vec![
            0xFF, b'a'
        ]))
    );
    // B15-1: the stored raw bytes are the production write's result.
    let _ = expected;
    let state = crate::emacs_core::font::alternative_font_registry_alist_snapshot_for_test();
    assert_eq!(state.len(), 1, "one registry entry is stored");
    assert_eq!(state[0].0.as_bytes(), &[0xFF, b'a']);
}

#[test]
fn merge_face_attribute_wrong_arity() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert!(eval.eval_str("(merge-face-attribute nil nil)").is_err());
}

#[test]
fn color_values_case_insensitive() {
    crate::test_utils::init_test_tracing();
    let result = builtin_color_values(&[Value::string("RED")]).unwrap();
    let rgb = list_to_vec(&result).unwrap();
    assert_eq!(rgb[0].as_int(), Some(65535));
    assert_eq!(rgb[1].as_int(), Some(0));
    assert_eq!(rgb[2].as_int(), Some(0));
}

#[test]
fn color_values_hex_lowercase() {
    crate::test_utils::init_test_tracing();
    let result = builtin_color_values(&[Value::string("#ff8000")]).unwrap();
    let rgb = list_to_vec(&result).unwrap();
    // #ff8000 approximates to yellow in the terminal palette.
    assert_eq!(rgb[0].as_int(), Some(65535));
    assert_eq!(rgb[1].as_int(), Some(65535));
    assert_eq!(rgb[2].as_int(), Some(0));
}

#[test]
fn color_values_invalid_hex_returns_nil() {
    crate::test_utils::init_test_tracing();
    let result = builtin_color_values(&[Value::string("#ggg")]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn color_values_from_color_spec_semantics() {
    crate::test_utils::init_test_tracing();
    let rgb_short =
        list_to_vec(&builtin_color_values_from_color_spec(&[Value::string("#000")]).unwrap())
            .unwrap();
    assert_eq!(
        rgb_short,
        vec![Value::fixnum(0), Value::fixnum(0), Value::fixnum(0)]
    );

    let rgb_12 = list_to_vec(
        &builtin_color_values_from_color_spec(&[Value::string("#111122223333")]).unwrap(),
    )
    .unwrap();
    assert_eq!(
        rgb_12,
        vec![
            Value::fixnum(4369),
            Value::fixnum(8738),
            Value::fixnum(13107)
        ]
    );

    assert!(
        builtin_color_values_from_color_spec(&[Value::string("#abcd")])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_color_values_from_color_spec(&[Value::string("bogus")])
            .unwrap()
            .is_nil()
    );

    let type_err = builtin_color_values_from_color_spec(&[Value::fixnum(1)])
        .expect_err("color-values-from-color-spec should enforce stringp");
    match type_err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected flow: {other:?}"),
    }
}

#[test]
fn color_values_from_color_spec_rejects_non_hex_bytes_without_panicking() {
    crate::test_utils::init_test_tracing();
    // Include two-, three-, and four-byte characters at slicing boundaries.
    for spec in [
        "#あ",
        "#éa",
        "#中",
        "#中文",
        "#한",
        "#😀ab",
        "#あい",
        "#日abc",
        "#123あ123456",
        "#1234567あ12",
        "#12+345",
        "#+00100000000",
    ] {
        let result = builtin_color_values_from_color_spec(&[Value::string(spec)]).unwrap();
        assert!(result.is_nil(), "invalid color spec: {spec}");
    }
}

/// GNU `parse_color_spec` (src/xfaces.c:976) recognizes `#RGB`, `rgb:R/G/B`
/// and `rgbi:R/G/B`, with 1-4 hex digits per component (or a float in [0,1]
/// for `rgbi`), normalizing each channel to [0,65535].  Anything else is nil.
/// A multi-byte character must not panic: GNU walks the spec's BYTES and
/// rejects non-hex ones (issue #431).
#[test]
fn color_values_from_color_spec_matches_gnu_numeric_specs() {
    crate::test_utils::init_test_tracing();
    let parse = |spec: &str| {
        let result = builtin_color_values_from_color_spec(&[Value::string(spec)]).unwrap();
        if result.is_nil() {
            return None;
        }
        list_to_vec(&result).map(|values| {
            values
                .iter()
                .map(|value| value.as_int().expect("fixnum channel"))
                .collect::<Vec<_>>()
        })
    };
    let expect = |spec: &str, channels: [i64; 3]| {
        assert_eq!(parse(spec), Some(channels.to_vec()), "spec {spec:?}");
    };

    // The issue reproduction: a non-ASCII payload returns nil, never panics.
    assert_eq!(parse("#あ"), None, "non-ASCII hex payload is not a color");
    assert_eq!(
        parse("rgb:あ/0/0"),
        None,
        "non-ASCII rgb component is not a color"
    );

    // Each format, and every 1-4 digit component length.
    expect("#abc", [43690, 48059, 52428]);
    expect("#aabbcc", [43690, 48059, 52428]);
    expect("#fff000000fff", [65520, 0, 4095]);
    expect("rgb:f/0/0", [65535, 0, 0]);
    expect("rgb:abc/def/012", [43978, 57085, 288]);
    expect("rgb:ffff/0000/0000", [65535, 0, 0]);
    expect("rgbi:1/0/0", [65535, 0, 0]);
    expect("rgbi:0.5/0/0", [32768, 0, 0]);
    // GNU lrint rounds ties to even: 0.3 * 65535 = 19660.5 -> 19660.
    expect("rgbi:0.1/0.2/0.3", [6554, 13107, 19660]);
    // strtod("") yields 0.0 with end == e, so an empty component is 0.
    expect("rgbi:/0/0", [0, 0, 0]);

    // Malformed specs.
    assert_eq!(
        parse("#ab"),
        None,
        "two hex digits do not divide into three components"
    );
    assert_eq!(parse("rgb:f/0"), None, "a missing component is not a color");
    assert_eq!(
        parse("rgb:f/0/0/0"),
        None,
        "a fourth component is not a color"
    );
    assert_eq!(
        parse("rgbi:2/0/0"),
        None,
        "components outside [0,1] are not colors"
    );
    assert_eq!(parse("#ggg"), None, "non-hex digits are not colors");
    assert_eq!(parse("#"), None, "a bare # is not a color");
}

#[test]
fn color_gray_and_supported_semantics() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert!(
        builtin_color_gray_p(&mut eval, &[Value::string("#000000")])
            .unwrap()
            .is_truthy()
    );
    assert!(
        builtin_color_gray_p(&mut eval, &[Value::string("#808080")])
            .unwrap()
            .is_truthy()
    );
    assert!(
        builtin_color_gray_p(&mut eval, &[Value::string("#ff0000")])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_color_gray_p(&mut eval, &[Value::string("#fff"), Value::NIL])
            .unwrap()
            .is_truthy()
    );

    let gray_color_type = builtin_color_gray_p(&mut eval, &[Value::fixnum(1)])
        .expect_err("color-gray-p should enforce stringp");
    match gray_color_type.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected flow: {other:?}"),
    }

    let gray_frame_type =
        builtin_color_gray_p(&mut eval, &[Value::string("#fff"), Value::fixnum(0)])
            .expect_err("color-gray-p should validate FRAME");
    match gray_frame_type.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("framep"), Value::fixnum(0)]);
        }
        other => panic!("unexpected flow: {other:?}"),
    }

    assert!(
        builtin_color_supported_p(&mut eval, &[Value::string("#123456")])
            .unwrap()
            .is_truthy()
    );
    assert!(
        builtin_color_supported_p(&mut eval, &[Value::string("#fff"), Value::NIL, Value::T])
            .unwrap()
            .is_truthy()
    );
    assert!(
        builtin_color_supported_p(&mut eval, &[Value::string("bogus"), Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );

    let supported_type = builtin_color_supported_p(&mut eval, &[Value::fixnum(1)])
        .expect_err("color-supported-p should enforce stringp");
    match supported_type.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(1)]);
        }
        other => panic!("unexpected flow: {other:?}"),
    }

    let supported_frame_type =
        builtin_color_supported_p(&mut eval, &[Value::string("#fff"), Value::fixnum(1)])
            .expect_err("color-supported-p should validate FRAME");
    match supported_frame_type.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("framep"), Value::fixnum(1)]);
        }
        other => panic!("unexpected flow: {other:?}"),
    }
}

#[test]
fn color_distance_semantics() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let black_white =
        builtin_color_distance(&mut eval, &[Value::string("#000"), Value::string("#fff")])
            .expect("color-distance should evaluate");
    match black_white.kind() {
        ValueKind::Fixnum(n) => assert!(n > 0),
        other => panic!("expected integer distance, got {other:?}"),
    }

    assert_eq!(
        builtin_color_distance(&mut eval, &[Value::string("#000"), Value::string("#000")]).unwrap(),
        Value::fixnum(0)
    );

    // Both colors collapse to black in tty-approx mode.
    assert_eq!(
        builtin_color_distance(&mut eval, &[Value::string("#000"), Value::string("#111")]).unwrap(),
        Value::fixnum(0)
    );
}

#[test]
fn xw_color_values_follow_gnu_x11_rgb_database() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .window_system = Some(Value::symbol("neo"));

    for (name, component) in [("gray", 190 * 257), ("DarkGray", 169 * 257)] {
        assert_eq!(
            builtin_xw_color_values_ctx(
                &eval,
                &[Value::string(name), Value::make_frame(frame_id.0)],
            )
            .expect("xw-color-values should evaluate"),
            Value::list(vec![
                Value::fixnum(component),
                Value::fixnum(component),
                Value::fixnum(component),
            ]),
            "{name}",
        );
    }
}

#[test]
fn color_distance_errors_match_oracle_shape() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let invalid_left =
        builtin_color_distance(&mut eval, &[Value::string("#00"), Value::string("#fff")])
            .unwrap_err();
    match invalid_left.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Invalid color"), Value::string("#00")]
            );
        }
        other => panic!("unexpected flow: {other:?}"),
    }

    let invalid_type =
        builtin_color_distance(&mut eval, &[Value::fixnum(1), Value::string("#fff")])
            .expect_err("color-distance should signal invalid color for non-string args");
    match invalid_type.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Invalid color"), Value::fixnum(1)]
            );
        }
        other => panic!("unexpected flow: {other:?}"),
    }

    let frame_err = builtin_color_distance(
        &mut eval,
        &[Value::string("#000"), Value::string("#fff"), Value::T],
    )
    .expect_err("color-distance should validate optional FRAME");
    match frame_err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("frame-live-p"), Value::T]);
        }
        other => panic!("unexpected flow: {other:?}"),
    }
}

#[test]
fn color_values_dark_gray_approximates_to_white() {
    crate::test_utils::init_test_tracing();
    let result = builtin_color_values(&[Value::string("DarkGray")]).unwrap();
    let rgb = list_to_vec(&result).unwrap();
    assert_eq!(rgb[0].as_int(), Some(65535));
    assert_eq!(rgb[1].as_int(), Some(65535));
    assert_eq!(rgb[2].as_int(), Some(65535));
}

#[test]
fn color_distance_accepts_the_terminal_default_sentinels() {
    // GNU's `tty_defined_color' (src/xfaces.c:1143-1174) seeds its Emacs_Color
    // with pixel = FACE_TTY_DEFAULT_COLOR and RGB (0, 0, 0) (:1150-1153), runs
    // `tty_lookup_color', and THEN -- only if the lookup left the pixel
    // unresolved -- maps the two sentinel names `face-background' returns on a
    // TTY frame to the terminal's default fg/bg pixels (:1160-1167).  Setting
    // the pixel is what makes the lookup succeed (:1170-1171); the RGB triple
    // stays at its zero defaults, which is why GNU measures both sentinels as
    // black.  `color-values' and `color-defined-p' still answer nil for them in
    // both editors, because those are Lisp and consult `tty-color-alist'; the
    // sentinel branch exists only in the C defined_color_hook, so
    // `color-distance' is the function that sees it.
    //
    // Expectations measured under GNU Emacs 31.0.90, not derived
    // (tmp/coord-colordist-probe.el).
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());

    for sentinel in ["unspecified-fg", "unspecified-bg"] {
        assert_eq!(
            builtin_color_distance(
                &mut eval,
                &[Value::string("black"), Value::string(sentinel)],
            )
            .unwrap_or_else(|e| panic!("{sentinel} must resolve, got {e:?}")),
            Value::fixnum(0),
            "{sentinel} resolves to the zero RGB defaults, so it measures as black"
        );
    }

    // Both sentinels are the same colour value, so the distance between them
    // is zero even though they name opposite ends of the frame.
    assert_eq!(
        builtin_color_distance(
            &mut eval,
            &[
                Value::string("unspecified-fg"),
                Value::string("unspecified-bg"),
            ],
        )
        .expect("both sentinels resolve"),
        Value::fixnum(0)
    );

    // A genuinely unknown name still signals in GNU, so the sentinel branch
    // must not turn into lenient parsing.
    match builtin_color_distance(
        &mut eval,
        &[Value::string("black"), Value::string("not-a-color")],
    )
    .expect_err("an unknown colour name still signals")
    .into_kind()
    {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Invalid color"), Value::string("not-a-color")]
            );
        }
        other => panic!("unexpected flow: {other:?}"),
    }
}

#[test]
fn uninterned_face_named_default_accepts_relative_height_and_preserves_cache_identity() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buf_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("F1", 800, 600, buf_id);
    let frame_val = Value::make_frame(frame_id.0);

    let _ = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword(":foreground"),
            Value::string("blue"),
            frame_val,
        ],
    )
    .expect("setting interned default face foreground succeeds");

    let uninterned_default = uninterned_symbol("default");
    assert_ne!(uninterned_default.bits(), Value::symbol("default").bits());

    builtin_internal_make_lisp_face(&mut eval, &[uninterned_default, frame_val])
        .expect("making uninterned face named default succeeds");
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            uninterned_default,
            Value::keyword(":height"),
            Value::make_float(1.5),
            frame_val,
        ],
    )
    .expect("uninterned face named default accepts relative :height");
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            uninterned_default,
            Value::keyword(":foreground"),
            Value::string("red"),
            frame_val,
        ],
    )
    .expect("uninterned face named default accepts :foreground");

    let table = runtime_face_table_from_frame_lisp_faces_resolved(
        &eval,
        frame_id,
        false,
        FaceColorResolver::for_gui(&eval),
    );
    assert!(
        table.faces.map.contains_key(&uninterned_default),
        "runtime face table must preserve uninterned face symbol identity"
    );
    assert!(
        table.faces.map.contains_key(&Value::symbol("default")),
        "runtime face table must preserve interned default face"
    );
    assert_ne!(
        table
            .faces
            .map
            .get(&uninterned_default)
            .and_then(|f| f.foreground),
        table
            .faces
            .map
            .get(&Value::symbol("default"))
            .and_then(|f| f.foreground),
        "uninterned face named default must not overwrite interned default face"
    );
}

#[test]
fn global_face_merge_action_preserves_tty_cache_for_default_and_nondefault() {
    assert_eq!(
        GlobalFaceMergeAction::select(true, Some(FrameFaceClass::Termcap), true, true),
        GlobalFaceMergeAction::TermcapCachedDefault
    );
    assert_eq!(
        GlobalFaceMergeAction::select(true, Some(FrameFaceClass::Termcap), true, false),
        GlobalFaceMergeAction::TermcapCachedDefault
    );
    assert_eq!(
        GlobalFaceMergeAction::select(true, Some(FrameFaceClass::Termcap), false, true),
        GlobalFaceMergeAction::RecordFrameInvalidation
    );
    assert_eq!(
        GlobalFaceMergeAction::select(true, Some(FrameFaceClass::WindowSystem), true, true),
        GlobalFaceMergeAction::WindowSystemDefault
    );
    assert_eq!(
        GlobalFaceMergeAction::select(true, Some(FrameFaceClass::Initial), true, true),
        GlobalFaceMergeAction::RecordFrameInvalidation
    );
    assert_eq!(
        GlobalFaceMergeAction::select(false, Some(FrameFaceClass::Termcap), true, true),
        GlobalFaceMergeAction::RecordDefinitionsOnly
    );
    assert_eq!(
        GlobalFaceMergeAction::select(false, Some(FrameFaceClass::Termcap), true, false),
        GlobalFaceMergeAction::RecordFrameInvalidation
    );
}
