use super::*;

use neomacs_display_protocol::glyph_matrix::{TerminalComposition, TerminalCompositionCell};
use neovm_display::window::DisplayFrameManagerExt;
use neovm_text::emacs_core::text_host::TextHost;
use neovm_value::emacs_char::UnicodeCategory;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_args_range, expect_max_args};
use neovm_value::value::ValueKind;
use neovm_value::value::scratch_bridge::{
    push_scratch_gc_root, restore_scratch_gc_roots, save_scratch_gc_roots,
};
use unicode_general_category::GeneralCategory;

use neovm_edit::buffer::CharPos0;
use neovm_eval::emacs_core::eval::Context;
use neovm_value::value::Value;
use neovm_value::value::list_to_vec;

use neovm_text::emacs_core::composite::*;

use neovm_value::error::{FlowKind, FlowResultExt as _};

use neovm_value::value::{equal_value, get_string_text_properties_table_for_value};

#[test]
fn compose_region_internal_min_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.insert("0123456789");
    }
    let result = compose_region_internal(&mut eval, vec![Value::fixnum(1), Value::fixnum(10)]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn compose_region_internal_max_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.insert("0123456789");
    }
    let result = compose_region_internal(
        &mut eval,
        vec![Value::fixnum(1), Value::fixnum(10), Value::NIL, Value::NIL],
    );
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn compose_region_internal_sets_composition_property() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.insert("abcdef");
    }
    let components = Value::list(vec![Value::fixnum('X' as i64), Value::fixnum('Y' as i64)]);

    compose_region_internal(
        &mut eval,
        vec![Value::fixnum(2), Value::fixnum(5), components, Value::NIL],
    )
    .expect("compose region");

    let prop = neovm_edit::emacs_core::textprop::builtin_get_text_property(
        &mut eval,
        vec![Value::fixnum(2), Value::symbol("composition")],
    )
    .expect("get composition property");
    assert!(prop.is_cons());
    let header = prop.cons_car();
    assert_eq!(header.cons_car().as_fixnum(), Some(3));
    assert!(equal_value(&header.cons_cdr(), &components, 0));
    assert!(prop.cons_cdr().is_nil());
}

#[test]
fn compose_region_internal_too_few_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = compose_region_internal(&mut eval, vec![Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn compose_region_internal_too_many_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = compose_region_internal(
        &mut eval,
        vec![
            Value::fixnum(1),
            Value::fixnum(10),
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ],
    );
    assert!(result.is_err());
}

#[test]
fn compose_region_internal_rejects_non_integer_positions() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = compose_region_internal(&mut eval, vec![Value::symbol("x"), Value::fixnum(10)]);
    assert!(result.is_err());
    let result = compose_region_internal(&mut eval, vec![Value::fixnum(1), Value::symbol("y")]);
    assert!(result.is_err());
}

#[test]
fn compose_region_internal_eval_range_checks() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.insert("abc");
    }
    let ok = compose_region_internal(&mut eval, vec![Value::fixnum(1), Value::fixnum(3)]);
    assert!(ok.is_ok());

    let out_of_range = compose_region_internal(&mut eval, vec![Value::fixnum(0), Value::fixnum(0)]);
    assert!(out_of_range.is_err());
}

#[test]
fn find_composition_internal_returns_nil_when_no_composition() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.insert("abcde");
    }
    let result = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(1), Value::fixnum(6), Value::NIL, Value::NIL],
    );
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

/// GNU's default `composition-function-table' rule for a combining mark looks
/// back one character and composes the base plus following marks via
/// `auto-composition-function'.  This is the path used by `string-glyph-split'
/// for decomposed graphemes.
#[test]
fn find_composition_internal_finds_automatic_combining_sequence_in_string() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    eval.eval_str("(set-window-buffer (selected-window) (current-buffer))")
        .expect("display current buffer in selected window");
    let string = Value::string("e\u{0301}");

    let found = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(0), Value::fixnum(1), string, Value::NIL],
    )
    .expect("find automatic composition");
    let items = list_to_vec(&found).expect("composition result");

    assert_eq!(items[0].as_fixnum(), Some(0));
    assert_eq!(items[1].as_fixnum(), Some(2));
    assert!(
        items[2].is_vector(),
        "automatic composition returns a shaped gstring"
    );

    let saved_acf = eval.visible_variable_value_or_nil("auto-composition-function");
    eval.obarray_mut()
        .set_symbol_value("auto-composition-function", Value::NIL);
    let no_func = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(0), Value::fixnum(1), string, Value::NIL],
    )
    .expect("nil auto-composition-function lookup");
    assert!(
        no_func.is_nil(),
        "auto-composition-function nil must return nil for automatic string composition (GNU #842)"
    );
    eval.obarray_mut()
        .set_symbol_value("auto-composition-function", saved_acf);

    eval.obarray_mut()
        .set_symbol_value("auto-composition-mode", Value::NIL);
    let inhibited = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(0), Value::fixnum(1), string, Value::NIL],
    )
    .expect("inhibited automatic composition lookup");
    assert!(
        inhibited.is_nil(),
        "auto-composition-mode nil must expose the two characters separately"
    );
}

/// GNU `find_automatic_composition` consults the rule attached to the trigger
/// character and applies its lookback before matching.  Javanese therefore
/// composes only the final consonant-plus-vowel syllable here; the preceding
/// zero-width consonants are not one whole script run.
#[test]
fn automatic_composition_spans_honor_rule_lookback_and_match_extent() {
    crate::test_utils::init_test_tracing();
    let eval = crate::test_utils::new_context();
    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let rule = Value::vector(vec![
        Value::string(r##"[ꦏ-ꦲ]ꦶ"##),
        Value::fixnum(1),
        Value::symbol("font-shape-gstring"),
    ]);
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![table, Value::fixnum(0xA9B6), Value::list(vec![rule])],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("install Javanese composition rule");

    let buffer = eval.edit.buffers.current_buffer().expect("current buffer");
    let spans = automatic_composition_spans(buffer, table, "ꦧꦱꦗꦮꦶ");

    assert_eq!(spans, vec![AutomaticCompositionSpan::new(3, 5)]);
}

/// GNU's default composition rule uses syntax-category escapes rather than a
/// literal Unicode range.  The first rule must win for a base followed by a
/// combining mark; falling through to the nil-pattern rule incorrectly treats
/// the mark as an orphan and makes terminal composition prepend a space.
#[test]
fn automatic_composition_spans_match_default_base_mark_category_rule() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let base_and_marks = Value::vector(vec![
        Value::string(r##"\c.\c^+"##),
        Value::fixnum(1),
        Value::symbol("compose-gstring-for-graphic"),
    ]);
    let orphan_mark = Value::vector(vec![
        Value::NIL,
        Value::fixnum(0),
        Value::symbol("compose-gstring-for-graphic"),
    ]);
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![
            table,
            Value::fixnum(0x1733),
            Value::list(vec![base_and_marks, orphan_mark]),
        ],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("install GNU's default combining-mark rules");
    let category_table = neovm_text::emacs_core::category::builtin_make_category_table(vec![])
        .expect("make category table");
    for category in ['.', '^'] {
        neovm_text::emacs_core::category::builtin_define_category(
            &mut eval,
            vec![
                Value::char(category),
                Value::string("automatic-composition test category"),
                category_table,
            ],
        )
        .expect("define category");
    }
    for (ch, category) in [('ᜨ', '.'), ('ᜳ', '^')] {
        neovm_text::emacs_core::category::builtin_modify_category_entry(
            &mut eval,
            vec![Value::char(ch), Value::char(category), category_table],
        )
        .expect("classify automatic-composition character");
    }
    neovm_text::emacs_core::category::builtin_set_category_table(&mut eval, vec![category_table])
        .expect("select category table");

    let buffer = eval.edit.buffers.current_buffer().expect("current buffer");
    let spans = automatic_composition_spans(buffer, table, "ᜨᜳ");

    assert_eq!(spans, vec![AutomaticCompositionSpan::new(0, 2)]);
}

/// GNU's Tai Tham rule treats a SAKOT-plus-consonant sequence as part of the
/// same automatic composition as its leading consonant.  This exercises the
/// nested repetition shape used by `tai-tham-composable-pattern`; stopping at
/// the SAKOT produces a second composition and changes terminal cell layout.
#[test]
fn automatic_composition_spans_keep_tai_tham_syllable_whole() {
    crate::test_utils::init_test_tracing();
    let eval = crate::test_utils::new_context();
    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let rule = Value::vector(vec![
        Value::string(r##"[ᩈᩅ]\(\(ᩢ\|᩠ᩅ\)\)*᩠?"##),
        Value::fixnum(0),
        Value::symbol("font-shape-gstring"),
    ]);
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![table, Value::char('ᩈ'), Value::list(vec![rule])],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("install reduced GNU Tai Tham composition rule");

    let buffer = eval.edit.buffers.current_buffer().expect("current buffer");
    let spans = automatic_composition_spans(buffer, table, "ᩈ᩠ᩅᩢ");

    assert_eq!(spans, vec![AutomaticCompositionSpan::new(0, 4)]);
}

/// Exact span boundaries selected by GNU Emacs 31 for the two Tai Tham
/// samples in etc/HELLO.  Keep the rule construction parallel to
/// `lisp/language/thai.el` so nested alternatives and repetitions cannot be
/// replaced by a Unicode-grapheme approximation.
#[test]
fn automatic_composition_spans_match_gnu_tai_tham_hello_samples() {
    crate::test_utils::init_test_tracing();
    let eval = crate::test_utils::new_context();
    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let consonant = r##"[ᨠ-ᩔ᪀-᪉᪐-᪙᪠-᪭]"##;
    let mark = r##"[̤͏้๊๋ᩕ-ᩗᩙ-ᩞᩡ-᩿᩼‌‍]"##;
    let sakot = "\u{1A60}";
    let commuting_mark = r##"[้-๋້໋᩵-᩼]"##;
    let mai_kang_lai = "\u{1A58}";
    let basic = format!(
        r##"{consonant}\({mai_kang_lai}*\({mark}\|{sakot}{commuting_mark}*{consonant}\)\)*"##
    );
    let pattern = format!(r##"{basic}\({mai_kang_lai}\({basic}\)?\)*{sakot}?"##);
    let rule = Value::vector(vec![
        Value::string(pattern),
        Value::fixnum(0),
        Value::symbol("font-shape-gstring"),
    ]);
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![
            table,
            Value::cons(Value::fixnum(0x1A20), Value::fixnum(0x1A54)),
            Value::list(vec![rule]),
        ],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("install GNU Tai Tham composition rule");

    let buffer = eval.edit.buffers.current_buffer().expect("current buffer");
    let left = automatic_composition_spans(buffer, table, "ᨣᩣᩴᨾᩮᩬᩥᨦ / ᨽᩣᩈᩣᩃ᩶ᩣ᩠ᨶᨶᩣ");
    let right = automatic_composition_spans(buffer, table, "ᩈ᩠ᩅᩢᩔ᩠ᨯᩦᨣᩕᩢ᩠ᨸ");

    assert_eq!(
        left,
        vec![
            AutomaticCompositionSpan::new(0, 3),
            AutomaticCompositionSpan::new(3, 7),
            AutomaticCompositionSpan::new(7, 8),
            AutomaticCompositionSpan::new(11, 13),
            AutomaticCompositionSpan::new(13, 15),
            AutomaticCompositionSpan::new(15, 20),
            AutomaticCompositionSpan::new(20, 22),
        ]
    );
    assert_eq!(
        right,
        vec![
            AutomaticCompositionSpan::new(0, 4),
            AutomaticCompositionSpan::new(4, 8),
            AutomaticCompositionSpan::new(8, 13),
        ]
    );
}

/// The loadup image installs the Tai Tham rule through `thai.el`.  Exercise
/// that real table value, including its reader-produced regexp string, rather
/// than only an equivalent rule assembled by this test.
#[test]
fn automatic_composition_spans_use_loadup_tai_tham_rule() {
    crate::test_utils::init_test_tracing();
    let eval = crate::test_utils::runtime_startup_context();
    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let buffer = eval.edit.buffers.current_buffer().expect("current buffer");

    let rules = super::super::chartable::ct_lookup(&table, 0x1A23)
        .ok()
        .and_then(|value| list_to_vec(&value))
        .expect("Tai Tham composition rules");
    let fields = rules[0].as_vector_data().expect("composition rule vector");
    assert!(
        fields.at(0).as_utf8_str().is_none(),
        "the loadup rule must exercise a valid Lisp regexp that is not UTF-8"
    );

    let spans = automatic_composition_spans(buffer, table, "ᨣᩣᩴᨾᩮᩬᩥᨦ / ᨽᩣᩈᩣᩃ᩶ᩣ᩠ᨶᨶᩣ");

    assert_eq!(
        spans,
        vec![
            AutomaticCompositionSpan::new(0, 3),
            AutomaticCompositionSpan::new(3, 7),
            AutomaticCompositionSpan::new(7, 8),
            AutomaticCompositionSpan::new(11, 13),
            AutomaticCompositionSpan::new(13, 15),
            AutomaticCompositionSpan::new(15, 20),
            AutomaticCompositionSpan::new(20, 22),
        ]
    );
}

#[test]
fn find_composition_internal_reports_composed_region() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.insert("abcde");
    }
    // (compose-region 2 4 "") => find-composition detail (2 4 [] t nil 0)
    compose_region_internal(
        &mut eval,
        vec![
            Value::fixnum(2),
            Value::fixnum(4),
            Value::string(""),
            Value::NIL,
        ],
    )
    .expect("compose-region-internal");

    // Without DETAIL-P: (FROM TO VALID-P).
    let plain_val = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(2), Value::NIL, Value::NIL, Value::NIL],
    )
    .expect("find-composition plain");
    let plain = neovm_value::value::list_to_vec(&plain_val).expect("list result");
    assert_eq!(plain.len(), 3);
    assert_eq!(plain[0].as_fixnum(), Some(2));
    assert_eq!(plain[1].as_fixnum(), Some(4));
    assert_eq!(plain[2], Value::T);

    // With DETAIL-P: (FROM TO COMPONENTS RELATIVE-P MOD-FUNC WIDTH).
    let detail_val = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(2), Value::NIL, Value::NIL, Value::T],
    )
    .expect("find-composition detail");
    let detail = neovm_value::value::list_to_vec(&detail_val).expect("list result");
    assert_eq!(detail.len(), 6);
    assert_eq!(detail[0].as_fixnum(), Some(2));
    assert_eq!(detail[1].as_fixnum(), Some(4));
    assert_eq!(detail[2].as_vector_data().map(|v| v.len()), Some(0)); // [] empty components
    assert_eq!(detail[3], Value::T); // relative-p
    assert!(detail[4].is_nil()); // mod-func
    assert_eq!(detail[5].as_fixnum(), Some(0)); // width

    // A position outside the composed region returns nil.
    let outside = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(1), Value::NIL, Value::NIL, Value::T],
    )
    .expect("find-composition outside");
    assert!(outside.is_nil());
}

#[test]
fn find_composition_internal_wrong_arity() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = find_composition_internal(&mut eval, vec![Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn find_composition_internal_type_checks() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let bad_pos = find_composition_internal(
        &mut eval,
        vec![
            Value::symbol("x"),
            Value::fixnum(10),
            Value::NIL,
            Value::NIL,
        ],
    );
    assert!(bad_pos.is_err());

    let bad_limit = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(1), Value::symbol("y"), Value::NIL, Value::NIL],
    );
    assert!(bad_limit.is_err());

    let bad_string = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(1), Value::NIL, Value::fixnum(1), Value::NIL],
    );
    assert!(bad_string.is_err());
}

#[test]
fn find_composition_internal_position_range_checks() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let zero = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(0), Value::NIL, Value::NIL, Value::NIL],
    );
    assert!(zero.is_err());

    let negative = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(-1), Value::NIL, Value::NIL, Value::NIL],
    );
    assert!(negative.is_err());
}

#[test]
fn composition_get_gstring_returns_vector_shape() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = composition_get_gstring(
        &mut eval,
        vec![
            Value::fixnum(0),
            Value::fixnum(1),
            Value::NIL,
            Value::string("ab"),
        ],
    );
    let result = result.unwrap();
    if !result.is_vector() {
        panic!("expected vector gstring");
    };
    let gs = result.as_vector_data().unwrap().clone();
    assert!(!gs.is_empty());
    assert!(gs[0].is_vector());
}

#[test]
fn composition_get_gstring_glyphs_carry_gnu_from_to_indices() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = composition_get_gstring(
        &mut eval,
        vec![
            Value::fixnum(0),
            Value::fixnum(3),
            Value::NIL,
            Value::string("-->"),
        ],
    )
    .unwrap();
    let gs = result.as_vector_data().expect("gstring vector").clone();
    // GNU `fill_gstring_body` sets each glyph's FROM and TO to the
    // character's index in the gstring (src/composite.c:889-891); the
    // terminal path copies the character code into the glyph CODE slot
    // (src/composite.c:907-916).  The gstring is [HEADER ID GLYPH...].
    for (i, ch) in "-->".chars().enumerate() {
        let glyph = gs[2 + i]
            .as_vector_data()
            .unwrap_or_else(|| panic!("glyph {i} missing"))
            .clone();
        assert_eq!(glyph[0], Value::fixnum(i as i64), "glyph {i} FROM");
        assert_eq!(glyph[1], Value::fixnum(i as i64), "glyph {i} TO");
        assert_eq!(glyph[2], Value::fixnum(ch as i64), "glyph {i} CHAR");
        assert_eq!(glyph[3], Value::fixnum(ch as i64), "glyph {i} CODE");
        assert_eq!(glyph[4], Value::fixnum(1), "glyph {i} WIDTH");
    }
    assert!(gs[2 + 3].is_nil(), "gstring terminator");
}

#[test]
fn composition_get_gstring_uses_gnu_subarray_bounds() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = composition_get_gstring(
        &mut eval,
        vec![
            Value::fixnum(-2),
            Value::fixnum(-1),
            Value::NIL,
            Value::string("abcd"),
        ],
    )
    .unwrap();
    let gs = result.as_vector_data().expect("gstring vector").clone();
    let header = gs[0].as_vector_data().expect("gstring header").clone();
    assert_eq!(
        header,
        vec![Value::symbol("utf-8-unix"), Value::fixnum('c' as i64)]
    );
}

#[test]
fn composition_get_gstring_nil_bounds_default_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = composition_get_gstring(
        &mut eval,
        vec![
            Value::NIL,
            Value::fixnum(2),
            Value::NIL,
            Value::string("abcd"),
        ],
    )
    .unwrap();
    let gs = result.as_vector_data().expect("gstring vector").clone();
    let header = gs[0].as_vector_data().expect("gstring header").clone();
    assert_eq!(
        header,
        vec![
            Value::symbol("utf-8-unix"),
            Value::fixnum('a' as i64),
            Value::fixnum('b' as i64),
        ]
    );
}

#[test]
fn composition_get_gstring_rejects_non_ascii_unibyte_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let raw = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF,
    ]));
    let result = composition_get_gstring(
        &mut eval,
        vec![Value::fixnum(0), Value::fixnum(1), Value::NIL, raw],
    );
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data.first().and_then(|value| value.as_utf8_str()),
                Some("Attempt to shape unibyte text")
            );
        }
        other => panic!("expected unibyte shaping error, got {other:?}"),
    }
}

#[test]
fn composition_get_gstring_wrong_arity() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = composition_get_gstring(&mut eval, vec![Value::fixnum(0)]);
    assert!(result.is_err());
}

#[test]
fn composition_get_gstring_type_checks() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let bad_from = composition_get_gstring(
        &mut eval,
        vec![
            Value::symbol("x"),
            Value::fixnum(5),
            Value::NIL,
            Value::string("hello"),
        ],
    );
    assert!(bad_from.is_err());

    let bad_to = composition_get_gstring(
        &mut eval,
        vec![
            Value::fixnum(0),
            Value::symbol("y"),
            Value::NIL,
            Value::string("hello"),
        ],
    );
    assert!(bad_to.is_err());

    let bad_string = composition_get_gstring(
        &mut eval,
        vec![
            Value::fixnum(0),
            Value::fixnum(5),
            Value::NIL,
            Value::fixnum(1),
        ],
    );
    assert!(bad_string.is_err());
}

#[test]
fn composition_get_gstring_range_errors() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let from_gt_to = composition_get_gstring(
        &mut eval,
        vec![
            Value::fixnum(2),
            Value::fixnum(1),
            Value::NIL,
            Value::string("ab"),
        ],
    );
    assert!(from_gt_to.is_err());

    let zero_length = composition_get_gstring(
        &mut eval,
        vec![
            Value::fixnum(0),
            Value::fixnum(0),
            Value::NIL,
            Value::string("ab"),
        ],
    );
    assert!(zero_length.is_err());
}

#[test]
fn composition_get_gstring_nil_string_uses_current_buffer_region() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("abcd");

    let result = composition_get_gstring(
        &mut eval,
        vec![Value::fixnum(2), Value::fixnum(4), Value::NIL, Value::NIL],
    )
    .unwrap();

    let gs = result.as_vector_data().expect("gstring vector").clone();
    let header = gs[0].as_vector_data().expect("gstring header").clone();
    assert_eq!(
        header,
        vec![
            Value::symbol("utf-8-unix"),
            Value::fixnum('b' as i64),
            Value::fixnum('c' as i64),
        ]
    );
}

#[test]
fn composition_get_gstring_nil_string_accepts_reversed_buffer_region() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("abcd");

    let result = composition_get_gstring(
        &mut eval,
        vec![Value::fixnum(4), Value::fixnum(2), Value::NIL, Value::NIL],
    )
    .unwrap();

    let gs = result.as_vector_data().expect("gstring vector").clone();
    let header = gs[0].as_vector_data().expect("gstring header").clone();
    assert_eq!(
        header,
        vec![
            Value::symbol("utf-8-unix"),
            Value::fixnum('b' as i64),
            Value::fixnum('c' as i64),
        ]
    );
}

#[test]
fn composition_get_gstring_nil_string_rejects_unibyte_buffer() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.set_multibyte_value(false);
        buffer.insert("abcd");
    }

    let result = composition_get_gstring(
        &mut eval,
        vec![Value::fixnum(1), Value::fixnum(2), Value::NIL, Value::NIL],
    );
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data.first().and_then(|value| value.as_utf8_str()),
                Some("Attempt to shape unibyte text")
            );
        }
        other => panic!("expected unibyte shaping error, got {other:?}"),
    }
}

/// GNU `Fcompose_region_internal` runs `validate_region`, which swaps START/END
/// so START <= END. An out-of-order region must compose, not signal
/// `args-out-of-range`.
/// GNU: (with-temp-buffer (insert "hello") (compose-region-internal 4 2)
///       (find-composition-internal 2 nil nil nil)) => (2 4 t)
#[test]
fn compose_region_internal_swaps_out_of_order_bounds() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.insert("hello");
    }
    // compose-region-internal 4 2 -- must swap to compose [2,4), not signal.
    compose_region_internal(&mut eval, vec![Value::fixnum(4), Value::fixnum(2)])
        .expect("compose-region-internal must swap, not signal args-out-of-range");

    let detail = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(2), Value::NIL, Value::NIL, Value::NIL],
    )
    .expect("find-composition");
    // Expect (2 4 t).
    let items = list_to_vec(&detail).expect("list");
    assert_eq!(
        items.len(),
        3,
        "got {:?}",
        crate::emacs_core::print::print_value(&detail)
    );
    assert_eq!(items[0].as_fixnum(), Some(2));
    assert_eq!(items[1].as_fixnum(), Some(4));
    assert_eq!(items[2], Value::T);
}

/// GNU `get_composition_id` rejects an even-length rule/components vector
/// (id = -1), so the detail call reports only `(FROM TO)`. The components for
/// `(compose-region 1 3 (list ?X ?Y))` reach the builtin as the list `(88 89)`.
/// GNU: (find-composition-internal 1 nil nil t) => (1 3)
#[test]
fn find_composition_internal_rejects_even_length_components() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.insert("abc");
    }
    let components = Value::list(vec![Value::fixnum('X' as i64), Value::fixnum('Y' as i64)]);
    compose_region_internal(
        &mut eval,
        vec![Value::fixnum(1), Value::fixnum(3), components, Value::NIL],
    )
    .expect("compose-region-internal");

    let detail = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(1), Value::NIL, Value::NIL, Value::T],
    )
    .expect("find-composition detail");
    // Even-length rule vector is invalid -> only (FROM TO) = (1 3).
    let items = list_to_vec(&detail).expect("list");
    assert_eq!(
        items.len(),
        2,
        "even-length composition must report only (FROM TO); got {}",
        crate::emacs_core::print::print_value(&detail)
    );
    assert_eq!(items[0].as_fixnum(), Some(1));
    assert_eq!(items[1].as_fixnum(), Some(3));
}

/// GNU computes the WIDTH of a rule-based composition from the leftmost/rightmost
/// overlap geometry, not the max component glyph width. Stacked `(tc . bc)`
/// rules (encoded to 19) give width 1, even though the rule code 19 displays as
/// a 2-column control glyph.
/// GNU: (compose-string-internal "hello" 0 3 [65 19 66 19 67]) then
///      (find-composition-internal 0 nil s t) => (0 3 [65 19 66 19 67] nil nil 1)
#[test]
fn find_composition_internal_rule_based_width_is_geometry() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    // Components as produced by `encode-composition-components` on
    // [?A (tc . bc) ?B (tc . bc) ?C]: (tc . bc) -> 1*12 + 7 = 19.
    let components = Value::vector(vec![
        Value::fixnum('A' as i64),
        Value::fixnum(19),
        Value::fixnum('B' as i64),
        Value::fixnum(19),
        Value::fixnum('C' as i64),
    ]);
    let s = Value::string("hello");
    let composed = compose_string_internal(vec![
        s,
        Value::fixnum(0),
        Value::fixnum(3),
        components,
        Value::NIL,
    ])
    .expect("compose-string-internal");

    let detail = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(0), Value::NIL, composed, Value::T],
    )
    .expect("find-composition detail");
    // (0 3 [65 19 66 19 67] nil nil 1)
    let items = list_to_vec(&detail).expect("list");
    assert_eq!(
        items.len(),
        6,
        "got {}",
        crate::emacs_core::print::print_value(&detail)
    );
    assert_eq!(items[0].as_fixnum(), Some(0));
    assert_eq!(items[1].as_fixnum(), Some(3));
    let expected_comps = Value::vector(vec![
        Value::fixnum(65),
        Value::fixnum(19),
        Value::fixnum(66),
        Value::fixnum(19),
        Value::fixnum(67),
    ]);
    assert!(
        equal_value(&items[2], &expected_comps, 0),
        "components mismatch: got {}",
        crate::emacs_core::print::print_value(&items[2])
    );
    assert_eq!(items[3], Value::NIL, "relative-p must be nil (rule-based)");
    assert_eq!(items[4], Value::NIL, "mod-func");
    assert_eq!(
        items[5].as_fixnum(),
        Some(1),
        "rule-based width must be geometry-computed (1), not max glyph width (2)"
    );
}

/// THE GATE for scanning a window's worth of text instead of a buffer's.
///
/// For every split point of a composing string, scanning only the tail --
/// started `MAX_AUTO_COMPOSITION_LOOKBACK` characters early, as GNU's own
/// bound requires -- must find exactly the spans the whole-text scan finds
/// starting at or after that point. If this holds, a bounded scan is a
/// faithful substitute for the whole-buffer sweep; if it does not, bounding
/// the scan would silently drop compositions, which on screen is a wrong
/// glyph rather than a slow one.
#[test]
fn bounded_scan_finds_the_same_spans_as_the_whole_text_scan() {
    crate::test_utils::init_test_tracing();
    let eval = crate::test_utils::new_context();
    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let rule = Value::vector(vec![
        Value::string(r##"[ꦏ-ꦲ]ꦶ"##),
        Value::fixnum(1),
        Value::symbol("font-shape-gstring"),
    ]);
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![table, Value::fixnum(0xA9B6), Value::list(vec![rule])],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("install Javanese composition rule");
    let buffer = eval.edit.buffers.current_buffer().expect("current buffer");

    // Several shapes: a composition at the end, in the middle, and two of them.
    for text in ["ꦧꦱꦗꦮꦶ", "ꦗꦮꦶabcꦗꦮꦶ", "abcꦗꦮꦶdef", "plain ascii only"]
    {
        let whole = automatic_composition_spans(buffer, table, text);
        let chars: Vec<char> = text.chars().collect();
        let offsets: Vec<usize> = text.char_indices().map(|(o, _)| o).collect();

        for split in 0..=chars.len() {
            let scan_from = split.saturating_sub(MAX_AUTO_COMPOSITION_LOOKBACK);
            let byte = offsets.get(scan_from).copied().unwrap_or(text.len());
            let bounded = automatic_composition_spans_in(buffer, table, &text[byte..], scan_from);

            let expected: Vec<_> = whole.iter().filter(|s| s.start() >= split).collect();
            let got: Vec<_> = bounded.iter().filter(|s| s.start() >= split).collect();
            assert_eq!(
                got, expected,
                "text {text:?} split at {split}: a scan started {MAX_AUTO_COMPOSITION_LOOKBACK} \
                 chars early must agree with the whole-text scan"
            );
        }
    }
}

/// The visible scan with the fast path gives what the scan without it gives,
/// for pure ASCII (no rule), ASCII with a rule on an ASCII trigger, and
/// non-ASCII compositions, and its memo follows text, table and range.
#[test]
fn visible_scan_fast_path_matches_the_full_scan() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let javanese = Value::vector(vec![
        Value::string(r##"[ꦏ-ꦲ]ꦶ"##),
        Value::fixnum(1),
        Value::symbol("font-shape-gstring"),
    ]);
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![table, Value::fixnum(0xA9B6), Value::list(vec![javanese])],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("install Javanese composition rule");
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();

    let spans =
        |eval: &crate::emacs_core::eval::Context, fast: bool, first: usize, budget: usize| {
            fast_path::set_override(Some(fast));
            let buffer = eval.edit.buffers.get(buffer_id).expect("buffer");
            let spans = buffer.automatic_composition_spans_visible(table, first, budget);
            fast_path::set_override(None);
            spans.as_ref().clone()
        };
    let check = |eval: &crate::emacs_core::eval::Context, what: &str| {
        let chars = eval
            .edit
            .buffers
            .get(buffer_id)
            .expect("buffer")
            .point_max_char_pos()
            .get();
        for (first, budget) in [(0, chars), (0, 5), (3, 40), (chars / 2, chars)] {
            // Twice with the fast path: the second call answers from the memo.
            let fast = spans(eval, true, first, budget);
            let again = spans(eval, true, first, budget);
            let full = spans(eval, false, first, budget);
            assert_eq!(fast, full, "{what}: range ({first}, {budget})");
            assert_eq!(again, full, "{what}: memo at ({first}, {budget})");
        }
    };

    eval.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .insert("plain ascii text, nothing composes here\n");
    check(&eval, "pure ascii");
    assert!(spans(&eval, true, 0, 100).is_empty());

    eval.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .insert("ꦧꦱꦗꦮꦶ and more ascii\n");
    check(&eval, "javanese");
    assert!(!spans(&eval, true, 0, 200).is_empty());

    // A rule on an ASCII trigger: the ASCII-only range must be scanned.
    let ligature = Value::vector(vec![
        Value::string("->"),
        Value::fixnum(1),
        Value::symbol("font-shape-gstring"),
    ]);
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![
            table,
            Value::fixnum('>' as i64),
            Value::list(vec![ligature]),
        ],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("install an ASCII ligature rule");
    check(&eval, "ascii rule, before the arrow");
    eval.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .insert("x -> y\n");
    check(&eval, "ascii rule");
    let chars = eval
        .edit
        .buffers
        .get(buffer_id)
        .expect("buffer")
        .point_max_char_pos()
        .get();
    let whole = eval
        .edit
        .buffers
        .get(buffer_id)
        .expect("buffer")
        .buffer_string();
    let arrow = whole
        .chars()
        .collect::<Vec<_>>()
        .windows(2)
        .position(|pair| pair == ['-', '>'])
        .expect("the arrow is in the buffer");
    let arrow_composes =
        |spans: &[AutomaticCompositionSpan]| spans.iter().any(|span| span.start() == arrow);
    assert!(
        arrow_composes(&spans(&eval, true, 0, chars)),
        "the arrow composes"
    );

    // Removing the rule changes no buffer tick: the memo must notice the
    // char-table write.
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![table, Value::fixnum('>' as i64), Value::NIL],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("remove the ASCII ligature rule");
    check(&eval, "ascii rule removed");
    assert!(
        !arrow_composes(&spans(&eval, true, 0, chars)),
        "the arrow no longer composes"
    );
}

#[test]
fn find_composition_internal_automatic_skips_lisp_font_at_and_passes_tty_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    let current_buffer = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .map(|frame| frame.id)
        .unwrap_or_else(|| {
            eval.frame_manager_mut().create_frame(
                "automatic-composition-tty",
                80,
                24,
                current_buffer,
            )
        });
    eval.eval_str("(set-window-buffer (selected-window) (current-buffer))")
        .expect("display current buffer in selected window");
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("cafe\u{0301}\n");

    // Advise `font-at` to count calls and wrap `auto-composition-function` to
    // observe the exact `font-object` passed by `shape_composition_gstring`.
    eval.eval_str(
        r#"(progn
             (defvar test-font-at-calls 0)
             (defvar test-seen-acf nil)
             (advice-add 'font-at :before
                         (lambda (&rest _args)
                           (setq test-font-at-calls (1+ test-font-at-calls))))
             (setq auto-composition-function
                   (lambda (func from to font-object string direction)
                     (setq test-seen-acf
                           (list func from to (framep font-object) font-object string direction))
                     (auto-compose-chars func from to font-object string direction))))"#,
    )
    .expect("install test hooks");

    let found = find_composition_internal(
        &mut eval,
        vec![Value::fixnum(4), Value::NIL, Value::NIL, Value::T],
    )
    .expect("find-composition-internal");

    let font_at_calls = eval
        .eval_str("test-font-at-calls")
        .expect("read test-font-at-calls");
    assert_eq!(
        font_at_calls.as_fixnum(),
        Some(0),
        "automatic composition must not invoke Lisp font-at"
    );

    let items = list_to_vec(&found).expect("expected automatic composition (4 6 gstring)");
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].as_fixnum(), Some(4));
    assert_eq!(items[1].as_fixnum(), Some(6));
    let gstring = items[2]
        .as_vector_data()
        .expect("third slot must be a gstring vector");
    let g0_item = gstring.at(2);
    let g0 = g0_item
        .as_vector_data()
        .expect("first glyph in shaped terminal gstring");
    let g1_item = gstring.at(3);
    let g1 = g1_item
        .as_vector_data()
        .expect("second glyph in shaped terminal gstring");
    assert_eq!(
        (g0.at(0).as_fixnum(), g0.at(1).as_fixnum()),
        (Some(0), Some(1)),
        "compose-gstring-for-terminal must merge glyph 0 to [0..1]"
    );
    assert_eq!(
        (g1.at(0).as_fixnum(), g1.at(1).as_fixnum()),
        (Some(0), Some(1)),
        "compose-gstring-for-terminal must merge glyph 1 to [0..1]"
    );

    let seen = eval.eval_str("test-seen-acf").expect("read test-seen-acf");
    let seen_items = list_to_vec(&seen).expect("auto-composition-function must have been called");
    assert_eq!(seen_items[1].as_fixnum(), Some(4));
    assert_eq!(seen_items[2].as_fixnum(), Some(6));
    assert_eq!(
        seen_items[3],
        Value::T,
        "TTY frame must satisfy (framep ...)"
    );
    assert_eq!(
        seen_items[4],
        Value::make_frame(frame_id.0),
        "TTY auto-composition-function must receive win->frame"
    );
}

/// Regression for #51 (CI run 46156792652): `compose-region-internal` constructs
/// `prop = ((LEN . COMPONENTS) . MOD)` in Rust and hands it to
/// `builtin_put_text_property`, which runs `signal_before_property_change`
/// (`undo-auto--undoable-change` / `before-change-functions`). Without rooting
/// `prop` across those callbacks, a GC firing in `before-change-functions` or
/// `undo-auto--undoable-change` frees `prop`'s cons cells before
/// `put_text_property_in_buffer_byte_range` stores them, letting the undo entry
/// overwrite the `'composition` property.
///
/// GNU Emacs 31.1 (`a360712c9d`, `src/composite.c:624-633` `compose_text`,
/// `src/textprop.c:78-95` `modify_text_properties`) keeps `prop` alive on its
/// conservatively-scanned C stack, returning `((2 . "X"))`.
#[test]
fn compose_region_internal_roots_composition_property_across_before_change_gc() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.eval_str(
        r#"(progn
             (set-buffer (get-buffer-create "*compose-gc-root*"))
             (erase-buffer)
             (setq buffer-undo-list nil)
             (let ((i 0))
               (while (< i 20)
                 (let ((p (point)))
                   (insert (format "C%03d\n" i))
                   (let ((before-change-functions
                          (list (lambda (_b _e)
                                  (garbage-collect)
                                  (cons (quote clobber) i)))))
                     (compose-region-internal (+ p 3) (point) "X")))
                 (setq i (+ i 1)))))"#,
    )
    .expect("compose-region-internal loop under before-change GC");

    for i in 0..20 {
        let pos = 4 + i * 5;
        let prop = eval
            .eval_str(&format!("(get-text-property {pos} 'composition)"))
            .expect("read composition property");
        assert_eq!(
            crate::emacs_core::print::print_value(&prop),
            "((2 . \"X\"))",
            "composition property at iteration {i} (pos {pos}) must survive GC during before-change hooks"
        );
        let display = composition_display_text_for_property(prop)
            .expect("composition property must remain valid after before-change GC");
        assert_eq!(display.text(), "X");
        assert_eq!(display.char_len(), 2);
    }
}

/// GH #840 Wave 2 (W2-2a): a narrow visible composition scan (e.g. `next-line`
/// -> `vertical-motion` query) strictly covered by a wider cached viewport scan
/// must hit the wider cached spans without re-scanning or evicting the wider
/// viewport cache (so the following full redisplay also hits with 0 bytes
/// scanned), while matching fresh uncached scans bit-for-bit including across
/// straddling spans, ASCII ligatures, and multi-byte triggers.
#[test]
fn narrow_visible_query_hits_wider_cached_composition_spans_without_rescanning() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let combining = Value::vector(vec![
        Value::string("[a-z][\u{0300}-\u{036F}]+"),
        Value::fixnum(1),
        Value::symbol("font-shape-gstring"),
    ]);
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![
            table,
            Value::cons(Value::fixnum(0x0300), Value::fixnum(0x036F)),
            Value::list(vec![combining]),
        ],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("install combining mark rule");
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let mut text = String::new();
    for i in 0..160usize {
        text.push_str(&format!(
            "Line {i:03}: cafe\u{0301} na\u{0308}ive re\u{0301}sume\u{0301} plain ascii padding\n"
        ));
    }
    eval.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .insert(&text);
    let total_chars = eval
        .edit
        .buffers
        .get(buffer_id)
        .expect("buffer")
        .point_max_char_pos()
        .get();

    // Prime full viewport cache [0, total_chars).
    let buffer = eval.edit.buffers.get(buffer_id).expect("buffer");
    let _ = neovm_text::emacs_core::composite::take_bytes_scanned();
    let wide = buffer.automatic_composition_spans_visible(table, 0, total_chars);
    assert!(
        neovm_text::emacs_core::composite::take_bytes_scanned() > 0,
        "initial wide scan must scan buffer bytes"
    );
    assert!(
        !wide.is_empty(),
        "expected combining-mark composition spans"
    );

    // Narrow query strictly inside [0, total_chars) + follow-up wide redisplay
    // must scan ZERO bytes and match fresh uncached spans bit-for-bit.
    let narrow = buffer.automatic_composition_spans_visible(table, 2000, 400);
    let wide_again = buffer.automatic_composition_spans_visible(table, 0, total_chars);
    let bytes_after = neovm_text::emacs_core::composite::take_bytes_scanned();
    assert_eq!(
        bytes_after, 0,
        "narrow subset query + follow-up wide viewport query must scan 0 bytes, scanned {bytes_after}"
    );
    assert_eq!(wide_again.as_ref(), wide.as_ref());

    fast_path::set_override(Some(false));
    let narrow_uncached = buffer.automatic_composition_spans_visible(table, 2000, 400);
    fast_path::set_override(None);
    assert_eq!(
        narrow.as_ref(),
        narrow_uncached.as_ref(),
        "subset hit must match uncached narrow scan bit-for-bit"
    );

    // Explicit straddle fallback check: pick a cached span inside [0, total_chars)
    // and query with `end` splitting that span so `straddles_end` fires.
    // The query must fall back to a fresh scan (bytes_scanned > 0), match the
    // uncached result bit-for-bit, and keep the wider viewport cache intact so
    // the subsequent wide redisplay still hits with 0 bytes scanned.
    let target_span = wide
        .iter()
        .find(|s| s.start() > 500 && s.end() - s.start() >= 2 && s.end() + 500 < total_chars)
        .copied()
        .expect("wide scan must contain an interior multi-char span");
    // `automatic_composition_spans_visible(table, first, budget)` computes
    // `end = first + budget + MAX_AUTO_COMPOSITION_LOOKBACK`. Choose `first` and
    // `budget` so `end == target_span.start() + 1`, strictly inside `target_span`.
    let straddle_end = target_span.start() + 1;
    let straddle_first = straddle_end.saturating_sub(MAX_AUTO_COMPOSITION_LOOKBACK + 64);
    let straddle_budget = straddle_end - MAX_AUTO_COMPOSITION_LOOKBACK - straddle_first;
    let _ = neovm_text::emacs_core::composite::take_bytes_scanned();
    let straddle =
        buffer.automatic_composition_spans_visible(table, straddle_first, straddle_budget);
    let straddle_bytes = neovm_text::emacs_core::composite::take_bytes_scanned();
    assert!(
        straddle_bytes > 0,
        "narrow query straddling span {:?} (end={straddle_end}) must fall back and scan bytes, scanned {straddle_bytes}",
        target_span
    );
    fast_path::set_override(Some(false));
    let straddle_uncached =
        buffer.automatic_composition_spans_visible(table, straddle_first, straddle_budget);
    fast_path::set_override(None);
    assert_eq!(
        straddle.as_ref(),
        straddle_uncached.as_ref(),
        "straddling narrow fallback must match uncached scan bit-for-bit"
    );
    let _ = neovm_text::emacs_core::composite::take_bytes_scanned();
    let wide_after_straddle = buffer.automatic_composition_spans_visible(table, 0, total_chars);
    assert_eq!(
        neovm_text::emacs_core::composite::take_bytes_scanned(),
        0,
        "straddling narrow fallback must preserve the wider viewport cache"
    );
    assert_eq!(wide_after_straddle.as_ref(), wide.as_ref());
}

/// GH #840 Wave 2 review (#21250): narrowing (`BEGV`/`ZV`) changes where
/// anchored composition patterns (`\'`, `` \` ``, `\>`, `\b`, `$`) match,
/// because GNU `autocmp_chars` (`src/composite.c:947`) calls
/// `fast_looking_at(..., limit=endpos)` bounded by `ZV`.
/// A wide cached scan ("cafe\u{0301}xyz" -> no span for `[a-z]\u{0301}\'`)
/// must NOT serve a subset hit after `(narrow-to-region 1 6)`, and the
/// narrowed cache must NOT serve a hit after `(widen)`.
#[test]
fn visible_composition_cache_invalidates_on_narrow_and_widen_for_anchored_rules() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let table = eval.visible_variable_value_or_nil("composition-function-table");
    let end_anchored = Value::vector(vec![
        Value::string("[a-z]\u{0301}\\'"),
        Value::fixnum(1),
        Value::symbol("compose-gstring-for-graphic"),
    ]);
    neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_symbols(
        vec![
            table,
            Value::fixnum(0x0301),
            Value::list(vec![end_anchored]),
        ],
        Some(eval.variables()),
        eval.symbol_mode(),
    )
    .expect("install end-anchored composition rule");
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .insert("cafe\u{0301}xyz");

    // 1. Wide buffer: "xyz" follows combining acute, so `\'` does not match.
    let wide_spans = eval
        .edit
        .buffers
        .get(buffer_id)
        .expect("buffer")
        .automatic_composition_spans_visible(table, 0, 100);
    assert!(
        wide_spans.is_empty(),
        "widened buffer must not match end-anchored rule: got {wide_spans:?}"
    );
    let wide_whole = eval
        .edit
        .buffers
        .get(buffer_id)
        .expect("buffer")
        .automatic_composition_spans(table);
    assert!(
        wide_whole.is_empty(),
        "widened whole-buffer scan must not match end-anchored rule: got {wide_whole:?}"
    );

    // 2. Narrow to [1, 6) = "cafe\u{0301}" (0-based [0, 5)): `\'` now matches at ZV!
    eval.eval_str("(narrow-to-region 1 6)")
        .expect("narrow-to-region 1 6");
    let narrow_spans = eval
        .edit
        .buffers
        .get(buffer_id)
        .expect("buffer")
        .automatic_composition_spans_visible(table, 0, 100);
    assert_eq!(
        narrow_spans.len(),
        1,
        "narrowed visible scan must invalidate wide cache and match [3, 5) at ZV: got {narrow_spans:?}"
    );
    assert_eq!((narrow_spans[0].start(), narrow_spans[0].end()), (3, 5));
    let narrow_whole = eval
        .edit
        .buffers
        .get(buffer_id)
        .expect("buffer")
        .automatic_composition_spans(table);
    assert_eq!(
        narrow_whole.as_ref(),
        narrow_spans.as_ref(),
        "narrowed whole-buffer cache must also invalidate on ZV change"
    );

    // 3. Widen back: must invalidate narrowed cache and return no spans again.
    eval.eval_str("(widen)").expect("widen");
    let rewiden_spans = eval
        .edit
        .buffers
        .get(buffer_id)
        .expect("buffer")
        .automatic_composition_spans_visible(table, 0, 100);
    assert!(
        rewiden_spans.is_empty(),
        "rewidened visible scan must invalidate narrowed cache: got {rewiden_spans:?}"
    );
}
