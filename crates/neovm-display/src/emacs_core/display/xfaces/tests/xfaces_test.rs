use super::*;

// --- FaceColorResolver::realize (spec -> realized color bridge) ---

#[test]
fn realize_standard_named_and_hex_specs() {
    crate::test_utils::init_test_tracing();
    use crate::face::{Color, SpecifiedColor};
    let r = FaceColorResolver::Standard(&EMPTY_PLATFORM_COLORS);
    assert_eq!(
        r.realize(&SpecifiedColor::parse("red")),
        Some(Color::rgb(255, 0, 0))
    );
    assert_eq!(
        r.realize(&SpecifiedColor::parse("#abc")),
        Some(Color::rgb(170, 187, 204))
    );
    assert_eq!(r.realize(&SpecifiedColor::parse("no-such-color")), None);
    assert_eq!(
        r.realize(&SpecifiedColor::Rgb(9, 8, 7)),
        Some(Color::rgb(9, 8, 7))
    );
    // Standard (non-Windows) policy matches GNU X11 `x_parse_color`:
    // `rgb:`/`RGB:` and `Red` resolve, `#000100020003` takes high bytes (0,0,0),
    // and leading/trailing whitespace is never trimmed.
    assert_eq!(
        r.realize(&SpecifiedColor::parse("rgb:ff/00/00")),
        Some(Color::rgb(255, 0, 0))
    );
    assert_eq!(
        r.realize(&SpecifiedColor::parse("RGB:ff/00/00")),
        Some(Color::rgb(255, 0, 0))
    );
    assert_eq!(
        r.realize(&SpecifiedColor::parse("Red")),
        Some(Color::rgb(255, 0, 0))
    );
    assert_eq!(
        r.realize(&SpecifiedColor::parse("#000100020003")),
        Some(Color::rgb(0, 0, 0))
    );
    assert_eq!(r.realize(&SpecifiedColor::parse(" red")), None);
    assert_eq!(r.realize(&SpecifiedColor::parse("red ")), None);
}

#[test]
fn realize_unspecified_and_frame_default_specs_stay_unrealized() {
    crate::test_utils::init_test_tracing();
    use crate::face::SpecifiedColor;
    // GNU realize_tty_face maps unspecified-fg/-bg to the frame defaults at
    // realization; in neomacs the frame default substitution happens earlier
    // (realize_default_lisp_face_for_frame rewrites the default face vector),
    // so at this boundary the specs realize to None and downstream frame
    // defaults apply — identical to the pre-split string behavior where
    // "unspecified-fg" failed the name lookup.
    for spec in [
        SpecifiedColor::Unspecified,
        SpecifiedColor::FrameForeground,
        SpecifiedColor::FrameBackground,
    ] {
        assert_eq!(
            FaceColorResolver::Standard(&EMPTY_PLATFORM_COLORS).realize(&spec),
            None
        );
        assert_eq!(
            FaceColorResolver::TtyPalette {
                tty: &TtyColorMap::default(),
                platform: &EMPTY_PLATFORM_COLORS,
            }
            .realize(&spec),
            None
        );
    }
}

#[test]
fn realize_tty_palette_wins_over_standard_parse() {
    crate::test_utils::init_test_tracing();
    use crate::face::{Color, SpecifiedColor};
    let mut palette = TtyColorMap::default();
    // xterm registers "white" as 229,229,229 — the palette must beat rgb.txt.
    palette.insert("white".to_owned(), Color::rgb(229, 229, 229));
    // A tty without 24-bit color approximates hex through the palette too
    // (GNU tty-color-desc -> tty-color-approximate), keyed by the exact
    // lface string.
    palette.insert("#ff0000".to_owned(), Color::rgb(205, 0, 0));
    let r = FaceColorResolver::TtyPalette {
        tty: &palette,
        platform: &EMPTY_PLATFORM_COLORS,
    };
    assert_eq!(
        r.realize(&SpecifiedColor::parse("white")),
        Some(Color::rgb(229, 229, 229))
    );
    assert_eq!(
        r.realize(&SpecifiedColor::parse("#ff0000")),
        Some(Color::rgb(205, 0, 0))
    );
    // Not in the palette: fall back to the standard parse, GNU's
    // failed-tty_lookup_color fallback.
    assert_eq!(
        r.realize(&SpecifiedColor::parse("gold")),
        Some(Color::rgb(255, 215, 0))
    );
    assert_eq!(r.realize(&SpecifiedColor::parse("no-such-color")), None);
}

#[test]
fn lisp_value_to_face_attr_realizes_at_the_boundary() {
    crate::test_utils::init_test_tracing();
    use crate::face::{Color, FaceAttrValue};
    let mut palette = TtyColorMap::default();
    palette.insert("white".to_owned(), Color::rgb(229, 229, 229));
    let tty = FaceColorResolver::TtyPalette {
        tty: &palette,
        platform: &EMPTY_PLATFORM_COLORS,
    };

    // fg/bg/distant-fg and underline colors realize through the stated
    // frame-class policy (GNU map_tty_color covers exactly fg, bg, and
    // underline).
    let expect_color = |got: Option<FaceAttrValue>, want: Color| match got {
        Some(FaceAttrValue::SpecifiedColor {
            specification,
            realized,
        }) => {
            assert_eq!(specification, crate::face::SpecifiedColor::parse("white"));
            assert_eq!(realized, Some(want));
        }
        Some(FaceAttrValue::Color(color)) => assert_eq!(color, want),
        other => panic!("expected color, got {other:?}"),
    };
    for attr in [
        LFaceAttr::Foreground,
        LFaceAttr::Background,
        LFaceAttr::DistantForeground,
    ] {
        expect_color(
            lisp_value_to_face_attr_resolved(attr, Value::string("white"), tty),
            Color::rgb(229, 229, 229),
        );
    }
    match lisp_value_to_face_attr_resolved(LFaceAttr::Underline, Value::string("white"), tty) {
        Some(FaceAttrValue::SpecifiedUnderline { underline, color }) => {
            assert_eq!(color, Some(crate::face::SpecifiedColor::parse("white")));
            assert_eq!(underline.color, Some(Color::rgb(229, 229, 229)));
        }
        other => panic!("expected underline, got {other:?}"),
    }
    // Overline/strike-through/box color shorthands are NOT tty-mapped in
    // GNU; they keep the context-free standard parse.
    for attr in [LFaceAttr::Overline, LFaceAttr::StrikeThrough] {
        expect_color(
            lisp_value_to_face_attr_resolved(attr, Value::string("white"), tty),
            Color::rgb(255, 255, 255),
        );
    }
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, Value::string("white"), tty) {
        Some(FaceAttrValue::Box(b)) => assert_eq!(b.color, Some(Color::rgb(255, 255, 255))),
        other => panic!("expected box, got {other:?}"),
    }
    // Frame-default tokens retain their source without painting a color at
    // this boundary; the frame-specific realization applies them later.
    for (attr, token, resolver) in [
        (LFaceAttr::Foreground, "unspecified-fg", tty),
        (
            LFaceAttr::Background,
            "unspecified-bg",
            FaceColorResolver::Standard(&EMPTY_PLATFORM_COLORS),
        ),
    ] {
        match lisp_value_to_face_attr_resolved(attr, Value::string(token), resolver) {
            Some(FaceAttrValue::SpecifiedColor {
                specification,
                realized,
            }) => {
                assert_eq!(specification, crate::face::SpecifiedColor::parse(token));
                assert_eq!(realized, None);
            }
            other => panic!("expected retained frame-default source, got {other:?}"),
        }
    }
}

/// GNU color slots hold a string or one of the three static sentinels.
/// `map_tty_color` maps only `STRINGP` (`src/xfaces.c:6620-6648`). A symbol
/// is not a color, including a fresh symbol whose name is `unspecified`
/// or `red`. The static `Qunspecified` stays `FaceAttrValue::Unspecified`.
#[test]
fn uninterned_symbol_named_unspecified_is_not_a_color() {
    crate::test_utils::init_test_tracing();
    use crate::face::{Color, FaceAttrValue};

    let seed = Value::from_sym_id(WellKnown::Unspecified.id());
    let fresh = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("unspecified"));
    let red_symbol = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("red"));
    assert_ne!(fresh.bits(), seed.bits());
    assert_eq!(fresh.as_bare_symbol_name(), Some("unspecified"));
    assert_eq!(red_symbol.as_bare_symbol_name(), Some("red"));

    let resolver = FaceColorResolver::Standard(&EMPTY_PLATFORM_COLORS);
    for attr in [
        LFaceAttr::Foreground,
        LFaceAttr::Background,
        LFaceAttr::DistantForeground,
    ] {
        assert!(
            matches!(
                lisp_value_to_face_attr_resolved(attr, seed, resolver),
                Some(FaceAttrValue::Unspecified)
            ),
            "{attr:?} static unspecified"
        );
        match lisp_value_to_face_attr_resolved(attr, Value::string("red"), resolver) {
            Some(FaceAttrValue::SpecifiedColor { realized, .. }) => {
                assert_eq!(realized, Some(Color::rgb(255, 0, 0)));
            }
            other => panic!("{attr:?} string red must stay a color, got {other:?}"),
        }
        let got = lisp_value_to_face_attr_resolved(attr, fresh, resolver);
        assert!(
            got.is_none(),
            "{attr:?} fresh symbol named unspecified is not a color, got {got:?}"
        );
        let named = lisp_value_to_face_attr_resolved(attr, red_symbol, resolver);
        assert!(
            named.is_none(),
            "{attr:?} symbol named red is not a color, got {named:?}"
        );
        for sentinel in [
            Value::from_sym_id(WellKnown::KeywordIgnoreDefface.id()),
            Value::from_sym_id(WellKnown::Reset.id()),
        ] {
            let got = lisp_value_to_face_attr_resolved(attr, sentinel, resolver);
            assert!(
                got.is_none(),
                "{attr:?} ignore/reset is not a color name, got {got:?}"
            );
        }
    }

    // GNU box :color is STRINGP only (src/xfaces.c:6453-6461).
    let box_symbol = Value::list(vec![Value::keyword(":color"), red_symbol]);
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, box_symbol, resolver) {
        Some(FaceAttrValue::Box(border)) => assert!(
            border.color.is_none(),
            "symbol :color painted {:?}",
            border.color
        ),
        other => panic!("expected box, got {other:?}"),
    }
    let box_string = Value::list(vec![Value::keyword(":color"), Value::string("red")]);
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, box_string, resolver) {
        Some(FaceAttrValue::Box(border)) => {
            assert_eq!(border.color, Some(Color::rgb(255, 0, 0)));
        }
        other => panic!("string box color must stay, got {other:?}"),
    }
}

#[test]
fn underline_position_t_preserves_gnu_descent_line_semantics() {
    crate::test_utils::init_test_tracing();
    use crate::face::{FaceAttrValue, UnderlinePosition};

    let underline = Value::list(vec![
        Value::keyword(":color"),
        Value::string("white"),
        Value::keyword(":position"),
        Value::T,
    ]);

    match lisp_value_to_face_attr_resolved(
        LFaceAttr::Underline,
        underline,
        FaceColorResolver::Standard(&EMPTY_PLATFORM_COLORS),
    ) {
        Some(FaceAttrValue::SpecifiedUnderline { underline, color }) => {
            assert_eq!(color, Some(crate::face::SpecifiedColor::parse("white")));
            assert_eq!(
                underline.color,
                Some(crate::face::Color::rgb(255, 255, 255))
            );
            assert_eq!(
                underline.position,
                UnderlinePosition::DescentLine { pixels_above: 0 },
                "GNU :position t places the underline on the descent line"
            );
        }
        other => panic!("expected underline, got {other:?}"),
    }
}

/// The palette entry a TTY frame realizes to carries the INDEX
/// `tty-color-desc` returned, and it survives realization -- that number is
/// GNU's whole realized colour on a terminal (`map_tty_color` stores it in
/// `face->foreground`, src/xfaces.c:6640-6648) and the only thing
/// `turn_on_face` writes (src/term.c:2093-2117).
///
/// The two rows are read out of GNU 31.0.90 on a real pty with COLORTERM unset
/// and TERM=xterm-256color:
///
/// ```text
/// (tty-color-desc "white")   => ("white" 7 58853 58853 58853)
/// (tty-color-desc "#afafaf") => ("color-145" 145 44975 44975 44975)
/// ```
#[test]
fn realized_tty_colour_keeps_the_index_tty_color_desc_returned() {
    crate::test_utils::init_test_tracing();
    use crate::face::{Color, SpecifiedColor};
    use neomacs_display_protocol::TerminalColor;
    let mut palette = TtyColorMap::default();
    palette.insert(
        "white".to_owned(),
        Color::rgb(229, 229, 229).with_terminal(TerminalColor::Indexed(7)),
    );
    palette.insert(
        "#afafaf".to_owned(),
        Color::rgb(175, 175, 175).with_terminal(TerminalColor::Indexed(145)),
    );
    let r = FaceColorResolver::TtyPalette {
        tty: &palette,
        platform: &EMPTY_PLATFORM_COLORS,
    };
    assert_eq!(
        r.realize(&SpecifiedColor::parse("white"))
            .and_then(|c| c.terminal),
        Some(TerminalColor::Indexed(7))
    );
    assert_eq!(
        r.realize(&SpecifiedColor::parse("#afafaf"))
            .and_then(|c| c.terminal),
        Some(TerminalColor::Indexed(145))
    );
    // A name the palette could not resolve keeps the context-free parse and
    // therefore has NO terminal colour: GNU leaves the pixel at
    // FACE_TTY_DEFAULT_COLOR there, and `face_tty_specified_color`
    // (src/dispextern.h:1933-1936) makes `turn_on_face` emit nothing rather
    // than a colour nobody computed.
    assert_eq!(
        r.realize(&SpecifiedColor::parse("gold"))
            .and_then(|c| c.terminal),
        None
    );
    // A GUI frame realizes the same spec with no terminal colour at all.
    assert_eq!(
        FaceColorResolver::Standard(&EMPTY_PLATFORM_COLORS)
            .realize(&SpecifiedColor::parse("white"))
            .and_then(|c| c.terminal),
        None
    );
}

/// Two colours that LOOK the same but write different bytes are different
/// realized colours, so a face cache keyed by colour cannot serve one for the
/// other.
#[test]
fn a_realized_colour_is_not_equal_to_the_same_rgb_without_its_index() {
    crate::test_utils::init_test_tracing();
    use crate::face::Color;
    use neomacs_display_protocol::TerminalColor;
    let plain = Color::rgb(255, 0, 0);
    assert_ne!(plain, plain.with_terminal(TerminalColor::Indexed(9)));
    assert_ne!(
        plain.with_terminal(TerminalColor::Indexed(1)),
        plain.with_terminal(TerminalColor::Indexed(9))
    );
}

#[test]
fn register_bootstrap_vars_matches_gnu_defaults() {
    crate::test_utils::init_test_tracing();
    let mut obarray = Obarray::new();
    register_bootstrap_vars(&mut obarray);

    assert_eq!(
        obarray.symbol_value_copied("face-default-stipple"),
        Some(Value::string("gray3"))
    );
    assert_eq!(
        obarray.symbol_value_copied("face-near-same-color-threshold"),
        Some(Value::fixnum(30_000))
    );
    assert_eq!(
        obarray.symbol_value_copied("face-font-lax-matched-attributes"),
        Some(Value::T)
    );

    let table = obarray
        .symbol_value_copied("face--new-frame-defaults")
        .expect("face--new-frame-defaults");
    if !table.is_hash_table() {
        panic!("face--new-frame-defaults must be a hash table");
    };
    let test = table.as_hash_table().unwrap().test;
    assert_eq!(test, HashTableTest::Eq);
}

#[test]
fn frame_face_hash_table_eval_has_initialized_default_face() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let out = builtin_frame_face_hash_table(&mut eval, &[Value::NIL])
        .expect("live frame face hash table");
    if !out.is_hash_table() {
        panic!("expected hash table");
    };
    let default = lookup_frame_face_hash_entry(out, Value::symbol("default"))
        .expect("selected frame should have a default Lisp face vector");
    assert!(default.is_vector());
}

#[test]
fn frame_face_hash_table_eval_returns_stable_frame_owned_table() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let first =
        builtin_frame_face_hash_table(&mut eval, &[Value::NIL]).expect("first face hash table");
    let second =
        builtin_frame_face_hash_table(&mut eval, &[Value::NIL]).expect("second face hash table");
    assert_eq!(first, second);
}

#[test]
fn ensure_startup_compat_variables_backfills_missing_xfaces_state() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    // GNU protects these forwarded built-ins from makunbound (data.c:
    // 1799-1808). A normal nil assignment to the object-forwarded table
    // reaches the repair branch without detaching any built-in value cell.
    eval.set_variable("face--new-frame-defaults", Value::NIL);
    assert_eq!(
        eval.obarray()
            .symbol_value_copied("face--new-frame-defaults"),
        Some(Value::NIL)
    );

    ensure_startup_compat_variables(&mut eval);

    assert_eq!(
        eval.obarray().symbol_value_copied("face-default-stipple"),
        Some(Value::string("gray3"))
    );
    let table = eval
        .obarray()
        .symbol_value_copied("face--new-frame-defaults")
        .expect("face hash table backfilled");
    if !table.is_hash_table() {
        panic!("face--new-frame-defaults must be a hash table");
    };
    let has_seeded_faces = {
        let hash_table = table.as_hash_table().unwrap();
        hash_table
            .get_value(Value::from_sym_id(neovm_value::intern::intern("default")))
            .is_some()
            && hash_table
                .get_value(Value::from_sym_id(neovm_value::intern::intern("mode-line")))
                .is_some()
    };
    assert!(
        has_seeded_faces,
        "face--new-frame-defaults should be preseeded with GNU face entries"
    );
}

#[test]
fn ensure_startup_compat_variables_reseeds_existing_face_defaults_table() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let table = Value::hash_table(HashTableTest::Eq);
    eval.set_variable("face--new-frame-defaults", table);

    ensure_startup_compat_variables(&mut eval);

    let table = eval
        .obarray()
        .symbol_value_copied("face--new-frame-defaults")
        .expect("face hash table should stay bound");
    let hash_table = table
        .as_hash_table()
        .expect("face--new-frame-defaults must remain a hash table");
    assert!(
        hash_table
            .get_value(Value::from_sym_id(neovm_value::intern::intern("mode-line")))
            .is_some(),
        "existing face--new-frame-defaults tables must be reseeded after dump load"
    );
}

#[test]
fn box_line_width_cons_pair_preserves_gnu_horizontal_line_width() {
    crate::test_utils::init_test_tracing();
    use crate::face::{BoxStyle, FaceAttrValue};

    let resolver = FaceColorResolver::Standard(&EMPTY_PLATFORM_COLORS);

    // Exact GNU `help-key-binding` spec (lisp/faces.el:3060):
    // `:box (:line-width (-1 . -1) :color "grey80")`
    // GNU `xfaces.c:6444-6446` reads `XCAR` as vertical width and `XCDR` as
    // horizontal width (`box_horizontal_line_width`), which controls vertical
    // row expansion in `IT_APPLY_FACE_BOX` (`xdisp.c:33569`).
    let help_key_binding = Value::list(vec![
        Value::keyword(":line-width"),
        Value::cons(Value::fixnum(-1), Value::fixnum(-1)),
        Value::keyword(":color"),
        Value::string("grey80"),
    ]);
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, help_key_binding, resolver) {
        Some(FaceAttrValue::Box(border)) => {
            assert_eq!(
                border.width, -1,
                "(-1 . -1) horizontal width must be -1, not defaulted to +1"
            );
            assert_eq!(border.vertical_width, -1);
            assert!(border.color.is_some());
        }
        other => panic!("expected box for help-key-binding spec, got {other:?}"),
    }

    // Asymmetric `(VWIDTH . HWIDTH)` (e.g. `wid-edit.el` `(1 . -1)`, `icons.el` `(3 . -1)`):
    // `car` is `box_vertical_line_width` and `cdr` is `box_horizontal_line_width`.
    let asymmetric_inside = Value::list(vec![
        Value::keyword(":line-width"),
        Value::cons(Value::fixnum(3), Value::fixnum(-1)),
        Value::keyword(":style"),
        Value::symbol("flat-button"),
    ]);
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, asymmetric_inside, resolver) {
        Some(FaceAttrValue::Box(border)) => {
            assert_eq!(border.vertical_width, 3);
            assert_eq!(border.width, -1);
            assert_eq!(border.style, BoxStyle::Flat);
        }
        other => panic!("expected box for asymmetric inside pair, got {other:?}"),
    }

    let asymmetric_outside = Value::list(vec![
        Value::keyword(":line-width"),
        Value::cons(Value::fixnum(2), Value::fixnum(3)),
    ]);
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, asymmetric_outside, resolver) {
        Some(FaceAttrValue::Box(border)) => {
            assert_eq!(border.vertical_width, 2);
            assert_eq!(border.width, 3);
        }
        other => panic!("expected box for asymmetric outside pair, got {other:?}"),
    }

    // Integer `:line-width N` sets `vertical = abs(N)`, `horizontal = N` (`xfaces.c:6449-6450`).
    let neg_integer = Value::list(vec![Value::keyword(":line-width"), Value::fixnum(-2)]);
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, neg_integer, resolver) {
        Some(FaceAttrValue::Box(border)) => {
            assert_eq!(border.vertical_width, 2);
            assert_eq!(border.width, -2);
        }
        other => panic!("expected box for negative integer width, got {other:?}"),
    }

    let pos_integer = Value::list(vec![Value::keyword(":line-width"), Value::fixnum(2)]);
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, pos_integer, resolver) {
        Some(FaceAttrValue::Box(border)) => {
            assert_eq!(border.vertical_width, 2);
            assert_eq!(border.width, 2);
        }
        other => panic!("expected box for positive integer width, got {other:?}"),
    }

    // Direct `(VWIDTH . HWIDTH)` cons as the `:box` value (`xfaces.c:6410-6418`).
    let direct_pair = Value::cons(Value::fixnum(2), Value::fixnum(-3));
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, direct_pair, resolver) {
        Some(FaceAttrValue::Box(border)) => {
            assert_eq!(border.vertical_width, 2);
            assert_eq!(border.width, -3);
            assert_eq!(border.style, BoxStyle::Simple);
            assert!(border.color.is_none());
        }
        other => panic!("expected box for direct (V . H) pair, got {other:?}"),
    }
}

#[test]
fn lisp_value_to_face_attr_box_matches_gnu_nil_zero_invalid_and_improper_plist() {
    crate::test_utils::init_test_tracing();
    use crate::face::{BoxBorder, BoxStyle, Face, FaceAttrValue, FaceDecoration};

    let resolver = FaceColorResolver::Standard(&EMPTY_PLATFORM_COLORS);

    // Explicit `:box nil` on a named face must become `Bool(false)` so
    // `Face::set_attribute` sets `FaceDecoration::Disabled` and overrides a
    // boxed parent face instead of staying `Unspecified`.
    let nil_attr = lisp_value_to_face_attr_resolved(LFaceAttr::Box, Value::NIL, resolver);
    assert!(
        matches!(nil_attr, Some(FaceAttrValue::Bool(false))),
        "expected Some(FaceAttrValue::Bool(false)) for :box nil, got {nil_attr:?}"
    );
    let mut parent = Face::new("boxed-parent");
    parent.set_attribute(
        LFaceAttr::Box,
        FaceAttrValue::Box(BoxBorder::uniform(None, 4, BoxStyle::Simple)),
    );
    let mut child = Face::new("child-no-box");
    child.set_attribute(
        LFaceAttr::Box,
        nil_attr.expect(":box nil must produce Bool(false)"),
    );
    assert_eq!(parent.merge(&child).box_border, FaceDecoration::Disabled);

    // Invalid `:box` values (`0`, floats, unknown symbols, vectors) must return
    // `None` rather than fabricating a zero-width or 1 px box.
    for invalid in [
        Value::fixnum(0),
        Value::make_float(1.5),
        Value::symbol("bogus"),
        Value::vector(vec![Value::fixnum(1)]),
    ] {
        let got = lisp_value_to_face_attr_resolved(LFaceAttr::Box, invalid, resolver);
        assert!(
            got.is_none(),
            "invalid :box {invalid:?} must not fabricate a box, got {got:?}"
        );
    }

    // Improper plist parses its valid prefix identically to `parse_box_value`
    // and GNU `realize_gui_face` (`src/xfaces.c:6430-6478`).
    let improper = Value::cons(
        Value::keyword(":line-width"),
        Value::cons(Value::fixnum(4), Value::symbol("bogus")),
    );
    match lisp_value_to_face_attr_resolved(LFaceAttr::Box, improper, resolver) {
        Some(FaceAttrValue::Box(border)) => {
            assert_eq!(border, BoxBorder::uniform(None, 4, BoxStyle::Simple));
        }
        other => panic!("expected Box(4) for improper plist, got {other:?}"),
    }
}

#[test]
fn ensure_startup_compat_variables_rehydrates_alternative_font_family_alist() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    // Clear the process-global table to simulate a freshly started process
    // that has just loaded a pdump image containing `face-font-family-alternatives`.
    let _ = builtin_internal_set_alternative_font_family_alist(&mut eval, &[Value::NIL])
        .expect("clear alternative families");
    assert_eq!(
        crate::emacs_core::font::capture_alternative_font_families("Monospace Serif")
            .unwrap()
            .iter()
            .collect::<Vec<_>>(),
        vec!["Monospace Serif"],
    );

    eval.set_variable(
        "face-font-family-alternatives",
        Value::list(vec![Value::list(vec![
            Value::string("Monospace Serif"),
            Value::string("Courier 10 Pitch"),
            Value::string("FreeMono"),
        ])]),
    );

    ensure_startup_compat_variables(&mut eval);

    assert_eq!(
        crate::emacs_core::font::capture_alternative_font_families("Monospace Serif")
            .unwrap()
            .iter()
            .collect::<Vec<_>>(),
        vec!["Monospace Serif", "Courier 10 Pitch", "FreeMono"],
        "pdump startup must rehydrate process-global alternative font families from face-font-family-alternatives"
    );
}

#[test]
fn ensure_startup_compat_variables_preserves_restored_created_faces_and_ids() {
    crate::test_utils::init_test_tracing();
    clear_font_cache_state();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let custom_face = "neo-672-dumped-custom-face";
    restore_created_faces_from_table(&[custom_face.to_owned()]);
    ensure_dynamic_face_id(custom_face);
    let (id_before, next_before) = FACE_ATTR_STATE.with(|slot| {
        let state = slot.borrow();
        (
            state
                .created_face_ids
                .get(&face_symbol_id(custom_face))
                .copied()
                .expect("dynamic face id assigned"),
            state.next_created_face_id,
        )
    });
    assert!(is_created_lisp_face(custom_face));

    eval.set_variable(
        "face-font-family-alternatives",
        Value::list(vec![Value::list(vec![
            Value::string("Monospace Serif"),
            Value::string("FreeMono"),
        ])]),
    );
    eval.set_variable(
        "face-font-registry-alternatives",
        Value::list(vec![Value::list(vec![
            Value::string("gb2312.1980"),
            Value::string("gb2312.80&gb8565.88"),
        ])]),
    );

    ensure_startup_compat_variables(&mut eval);

    assert!(
        is_created_lisp_face(custom_face),
        "ensure_startup_compat_variables must not wipe restored created_lisp_faces"
    );
    let (id_after, next_after) = FACE_ATTR_STATE.with(|slot| {
        let state = slot.borrow();
        (
            state
                .created_face_ids
                .get(&face_symbol_id(custom_face))
                .copied(),
            state.next_created_face_id,
        )
    });
    assert_eq!(
        id_after,
        Some(id_before),
        "restored created_face_ids must survive startup rehydration"
    );
    assert_eq!(
        next_after, next_before,
        "next_created_face_id must not reset and collide with stamped face ids"
    );

    // Calling the Lisp builtins directly at runtime must also preserve Lisp face definitions.
    let _ = builtin_internal_set_alternative_font_family_alist(
        &mut eval,
        &[Value::list(vec![Value::list(vec![
            Value::string("Monospace Serif"),
            Value::string("FreeMono"),
        ])])],
    )
    .expect("family alist builtin");
    let _ =
        builtin_internal_set_alternative_font_registry_alist(&[Value::list(vec![Value::list(
            vec![Value::string("iso8859-1"), Value::string("iso10646-1")],
        )])])
        .expect("registry alist builtin");
    assert!(
        is_created_lisp_face(custom_face),
        "internal-set-alternative-font-*-alist must not wipe Lisp face definitions"
    );
    let (id_after_builtin, next_after_builtin) = FACE_ATTR_STATE.with(|slot| {
        let state = slot.borrow();
        (
            state
                .created_face_ids
                .get(&face_symbol_id(custom_face))
                .copied(),
            state.next_created_face_id,
        )
    });
    assert_eq!(id_after_builtin, Some(id_before));
    assert_eq!(next_after_builtin, next_before);
}

#[test]
fn face_fontset_validation_canonicalization_inheritance_and_reset() {
    use neovm_eval::emacs_core::eval::Context;
    use neovm_value::error::FlowKind;

    crate::test_utils::init_test_tracing();
    crate::emacs_core::fontset::reset_fontset_registry();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame_val = Value::make_frame(frame_id.0);

    // 1. Headless/TTY frame: `default` :fontset is nil; setting on live TTY is
    //    a no-op; setting on frame=t signals window-system error unless `reset`.
    realize_default_lisp_face_for_frame(&mut eval, frame_id);
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("default"),
                Value::symbol(":fontset"),
                frame_val
            ],
        )
        .expect("tty default :fontset"),
        Value::NIL
    );
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol("fs-parent"), frame_val])
        .expect("make fs-parent");
    builtin_internal_make_lisp_face(&mut eval, &[Value::symbol("fs-child"), frame_val])
        .expect("make fs-child");
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("fs-parent"),
            Value::symbol(":fontset"),
            Value::string("no-such-fontset"),
            frame_val,
        ],
    )
    .expect("live TTY ignores :fontset");
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("fs-parent"),
                Value::symbol(":fontset"),
                frame_val
            ],
        )
        .expect("tty fs-parent :fontset stays unspecified"),
        Value::symbol("unspecified")
    );
    let err_headless = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("fs-parent"),
            Value::symbol(":fontset"),
            Value::string("fontset-default"),
            Value::T,
        ],
    )
    .expect_err("frame=t without window system must signal");
    match err_headless.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(
            sig.data,
            vec![Value::string(
                "Window system is not in use or not initialized"
            )]
        ),
        other => panic!("unexpected flow: {other:?}"),
    }
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("fs-parent"),
            Value::symbol(":fontset"),
            Value::symbol("reset"),
            Value::T,
        ],
    )
    .expect("reset succeeds even without window system");

    // 2. Switch to a GUI frame: `realize_default_lisp_face_for_frame` replaces
    //    the bootstrap/TTY `nil` slot with the canonical default fontset;
    //    validation & canonicalization match GNU `src/xfaces.c:3698-3715`.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .window_system = Some(Value::symbol("neo"));
    realize_default_lisp_face_for_frame(&mut eval, frame_id);
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("default"),
                Value::symbol(":fontset"),
                frame_val
            ],
        )
        .expect("gui default :fontset"),
        Value::string("-*-*-*-*-*-*-*-*-*-*-*-*-fontset-default")
    );

    let err_non_string = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("fs-parent"),
            Value::symbol(":fontset"),
            Value::symbol("unspecified"),
            frame_val,
        ],
    )
    .expect_err("unspecified must signal wrong-type-argument stringp like GNU");
    match err_non_string.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("stringp"), Value::symbol("unspecified")]
            );
        }
        other => panic!("unexpected flow: {other:?}"),
    }

    let err_invalid = builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("fs-parent"),
            Value::symbol(":fontset"),
            Value::string("no-such-fontset"),
            frame_val,
        ],
    )
    .expect_err("unknown fontset must signal Invalid fontset name");
    match err_invalid.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![
                    Value::string("Invalid fontset name"),
                    Value::string("no-such-fontset")
                ]
            );
        }
        other => panic!("unexpected flow: {other:?}"),
    }

    let custom_canonical = crate::emacs_core::fontset::new_fontset(
        "-*-*-*-*-*-*-*-*-*-*-*-*-fontset-myunit",
        &Value::NIL,
        None,
        None,
        None,
    )
    .expect("create custom fontset");
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("fs-parent"),
            Value::symbol(":fontset"),
            Value::string("fontset-myunit"),
            frame_val,
        ],
    )
    .expect("set alias fontset on GUI frame");
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("fs-parent"),
                Value::symbol(":fontset"),
                frame_val
            ],
        )
        .expect("canonicalized :fontset"),
        Value::string(&custom_canonical)
    );

    // 3. Realization & inheritance: child inheriting parent gets canonical fontset,
    //    and `reset` on child overrides inherited fontset back to None (default).
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("fs-child"),
            Value::symbol(":inherit"),
            Value::symbol("fs-parent"),
            frame_val,
        ],
    )
    .expect("set inherit");
    let remapping = FaceRemapping::default();
    let view = FrameFaceView::new(&eval, frame_id, false);
    let parent_face = view.resolve_named_with_remapping(Value::symbol("fs-parent"), &remapping);
    let child_face = view.resolve_named_with_remapping(Value::symbol("fs-child"), &remapping);
    assert_eq!(
        parent_face.fontset_runtime_string_owned().as_deref(),
        Some(custom_canonical.as_str())
    );
    assert_eq!(
        child_face.fontset_runtime_string_owned().as_deref(),
        Some(custom_canonical.as_str())
    );

    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("fs-child"),
            Value::symbol(":fontset"),
            Value::symbol("reset"),
            frame_val,
        ],
    )
    .expect("reset child :fontset");
    let view_after_reset = FrameFaceView::new(&eval, frame_id, false);
    let child_reset_face =
        view_after_reset.resolve_named_with_remapping(Value::symbol("fs-child"), &remapping);
    assert_eq!(child_reset_face.fontset_runtime_string_owned(), None);

    // 4. GNU `realize_default_face` (`src/xfaces.c:6030`) unconditionally
    //    overwrites `default`'s `:fontset` slot on GUI realization even if a
    //    user previously set a custom fontset on `default`.
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::symbol(":fontset"),
            Value::string("fontset-myunit"),
            frame_val,
        ],
    )
    .expect("set custom fontset on default face");
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("default"),
                Value::symbol(":fontset"),
                frame_val
            ],
        )
        .expect("default :fontset before realization"),
        Value::string(&custom_canonical)
    );
    realize_default_lisp_face_for_frame(&mut eval, frame_id);
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("default"),
                Value::symbol(":fontset"),
                frame_val
            ],
        )
        .expect("default :fontset overwritten on realization"),
        Value::string("-*-*-*-*-*-*-*-*-*-*-*-*-fontset-default")
    );

    // 5. GNU `check_window_system (NULL)` (`src/frame.c:117-142`) checks whether
    //    any window-system display is live, not just the selected frame. With
    //    a live GUI frame open and a TTY frame selected, `frame = t` must still
    //    validate and store `:fontset`.
    let buf = eval.edit.buffers.create_buffer("*fontset-tty-test*");
    let tty_frame_id = eval
        .frame_manager_mut()
        .create_frame("tty-selected", 80, 24, buf);
    eval.frame_manager_mut().select_frame(tty_frame_id);
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("fs-parent"),
            Value::symbol(":fontset"),
            Value::string("fontset-myunit"),
            Value::T,
        ],
    )
    .expect("frame=t :fontset succeeds when a live GUI frame exists even if TTY is selected");
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("fs-parent"),
                Value::symbol(":fontset"),
                Value::T,
            ],
        )
        .expect("frame=t :fontset canonicalized"),
        Value::string(&custom_canonical)
    );
}

#[test]
fn realize_keeps_startup_fontset_after_font_parameter_is_cleared() {
    use crate::face::FaceHeight;

    crate::test_utils::init_test_tracing();
    crate::emacs_core::fontset::reset_fontset_registry();

    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let frame_val = Value::make_frame(frame_id.0);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .window_system = Some(Value::symbol("neo"));

    // No opened font yet: GNU has no FRAME_FONTSET, so the slot is the
    // canonical default fontset name.
    realize_default_lisp_face_for_frame(&mut eval, frame_id);
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("default"),
                Value::symbol(":fontset"),
                frame_val
            ],
        )
        .expect("gui default :fontset before a frame font"),
        Value::string("-*-*-*-*-*-*-*-*-*-*-*-*-fontset-default")
    );

    let mut face = RuntimeFace::new("default");
    face.family = Some(Value::string("DejaVu Sans Mono"));
    face.height = Some(FaceHeight::Absolute(140));
    let opened = crate::emacs_core::font::build_font_object_with_pixel_size(&face, Some(14));
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .frame_font = Some(opened);

    // `iso10646-1` with no encoding alist targets latin. The range has to be
    // in `char-script-table` or `fontset_from_font` refuses to allocate.
    let table = Value::make_char_table(Value::symbol("char-script-table"), Value::NIL, 0);
    neovm_value::chartab::char_table_set_range_direct(
        table,
        0x00E0,
        0x00FF,
        Value::symbol("latin"),
        neovm_value::tagged::SymbolMode::Bare,
    );
    eval.set_variable("char-script-table", table);

    realize_default_lisp_face_for_frame(&mut eval, frame_id);
    let startup = builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::symbol(":fontset"),
            frame_val,
        ],
    )
    .expect("gui default :fontset after the frame font opens");
    let startup_name = startup
        .as_utf8_str()
        .expect("frame fontset name")
        .to_string();
    assert!(
        startup_name.ends_with("-fontset-startup"),
        "opening the frame font installs fontset-startup, got {startup_name}"
    );

    // GNU `fontset_from_font` pushes the new fontset's aliases onto
    // `Vfontset_alias_alist` (`src/fontset.c`); `fontset-name-p` reads that
    // variable with `rassoc`, so the short alias must be a cdr in it.
    let alias_alist = eval
        .builtin_var_value_by_name("fontset-alias-alist")
        .expect("fontset-alias-alist is bound");
    let mut cursor = alias_alist;
    let mut recorded = false;
    while cursor.is_cons() {
        let pair = cursor.cons_car();
        if pair.is_cons() && pair.cons_cdr().as_utf8_str() == Some("fontset-startup") {
            recorded = true;
            break;
        }
        cursor = cursor.cons_cdr();
    }
    assert!(
        recorded,
        "the startup alias is recorded in fontset-alias-alist: {alias_alist:?}"
    );

    // `x-create-frame-with-faces` then stores the user font request. With no
    // request that value is nil. `frame-set-background-mode` realizes again
    // immediately before `window-setup-hook` (`lisp/startup.el`).
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_parameter(Value::symbol("font-parameter"), Value::NIL);
    realize_default_lisp_face_for_frame(&mut eval, frame_id);
    assert_eq!(
        builtin_internal_get_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol("default"),
                Value::symbol(":fontset"),
                frame_val,
            ],
        )
        .expect("gui default :fontset after font-parameter is cleared"),
        Value::string(&startup_name)
    );
}

#[test]
fn frame_face_view_handles_circular_lists_and_plists_without_overflow() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let remapping = FaceRemapping::default();

    // 1. Circular flat list: `#1=(bold . #1#)` must terminate via Floyd cycle
    //    detection and apply `bold`.
    let circular_flat = eval
        .eval_str("(let ((x (list 'bold))) (setcdr x x) x)")
        .expect("circular flat list");
    let view = FrameFaceView::new(&eval, frame_id, false);
    let resolved = view.resolve_face_values_with_remapping(&[circular_flat], &remapping);
    assert_eq!(resolved.weight, Some(FontWeight::BOLD));

    // 2. Circular nested list: `#1=(#1#)` must stop cleanly at `MAX_FACE_REF_DEPTH`.
    let circular_nested = eval
        .eval_str("(let ((x (list nil))) (setcar x x) x)")
        .expect("circular nested list");
    let view = FrameFaceView::new(&eval, frame_id, false);
    let _ = view.resolve_face_values_with_remapping(&[circular_nested], &remapping);

    // 3. Circular inline plists of even (2-cell) and odd (1-cell, 3-cell) cycle
    //    lengths, plus circular `:inherit` (`#1=(:inherit #1#)`), and improper
    //    dotted plist tails must terminate cleanly and apply valid pairs.
    let circular_plist_2 = eval
        .eval_str(r##"(let ((p (list :foreground "#112233"))) (setcdr (cdr p) p) p)"##)
        .expect("2-cell circular plist");
    let circular_plist_1 = eval
        .eval_str("(let ((p (list :foreground))) (setcdr p p) p)")
        .expect("1-cell circular plist");
    let circular_plist_3 = eval
        .eval_str(
            r##"(let ((p (list :foreground "#112233" :weight))) (setcdr (cdr (cdr p)) p) p)"##,
        )
        .expect("3-cell circular plist");
    let circular_inherit = eval
        .eval_str("(let ((p (list :inherit nil))) (setcar (cdr p) p) p)")
        .expect("circular inherit plist");
    let improper_plist = eval
        .eval_str(r##"'(:foreground "#112233" . :bad)"##)
        .expect("improper dotted plist");
    let self_filtered = eval
        .eval_str("(let ((f (list :filtered nil nil))) (setcar (cdr (cdr f)) f) f)")
        .expect("self-referential :filtered");
    let view = FrameFaceView::new(&eval, frame_id, false);
    assert_eq!(
        view.resolve_face_values_with_remapping(&[circular_plist_2], &remapping)
            .foreground,
        Some(crate::face::Color::rgb(0x11, 0x22, 0x33))
    );
    let _ = view.resolve_face_values_with_remapping(&[circular_plist_1], &remapping);
    assert_eq!(
        view.resolve_face_values_with_remapping(&[circular_plist_3], &remapping)
            .foreground,
        Some(crate::face::Color::rgb(0x11, 0x22, 0x33))
    );
    let _ = view.resolve_face_values_with_remapping(&[circular_inherit], &remapping);
    assert_eq!(
        view.resolve_face_values_with_remapping(&[improper_plist], &remapping)
            .foreground,
        Some(crate::face::Color::rgb(0x11, 0x22, 0x33))
    );
    let _ = view.resolve_face_values_with_remapping(&[self_filtered], &remapping);
}

#[test]
fn frame_face_view_handles_mixed_tails_filtered_wrappers_and_raw_byte_colon() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    let remapping = FaceRemapping::default();

    // 1. Mixed plist tail with conflicting attribute: `'(bold :weight normal
    //    :foreground "#112233")` merges the plist tail intact first, then
    //    `bold` wins on `:weight` while `#112233` survives on `:foreground`.
    let mixed_plist = eval
        .eval_str(r##"'(bold :weight normal :foreground "#112233")"##)
        .expect("mixed plist tail");
    let view = FrameFaceView::new(&eval, frame_id, false);
    let resolved = view.resolve_face_values_with_remapping(&[mixed_plist], &remapping);
    assert_eq!(resolved.weight, Some(FontWeight::BOLD));
    assert_eq!(
        resolved.foreground,
        Some(crate::face::Color::rgb(0x11, 0x22, 0x33))
    );

    // 2. Mixed legacy-color tail: `'((:weight bold) foreground-color . "#445566")`.
    let mixed_legacy = eval
        .eval_str(r##"'((:weight bold) foreground-color . "#445566")"##)
        .expect("mixed legacy tail");
    let view = FrameFaceView::new(&eval, frame_id, false);
    let resolved = view.resolve_face_values_with_remapping(&[mixed_legacy], &remapping);
    assert_eq!(resolved.weight, Some(FontWeight::BOLD));
    assert_eq!(
        resolved.foreground,
        Some(crate::face::Color::rgb(0x44, 0x55, 0x66))
    );

    // 3. `(:filtered nil SPEC)` and mixed `:filtered` tail unwrap identically
    //    to `face_ref.rs`.
    let filtered_nil = eval
        .eval_str(r##"'(:filtered nil (:foreground "#123456"))"##)
        .expect("filtered nil");
    let mixed_filtered_tail = eval
        .eval_str(r##"'((:weight bold) :filtered nil (:foreground "#778899"))"##)
        .expect("mixed filtered tail");
    let view = FrameFaceView::new(&eval, frame_id, false);
    assert_eq!(
        view.resolve_face_values_with_remapping(&[filtered_nil], &remapping)
            .foreground,
        Some(crate::face::Color::rgb(0x12, 0x34, 0x56))
    );
    let resolved_tail = view.resolve_face_values_with_remapping(&[mixed_filtered_tail], &remapping);
    assert_eq!(resolved_tail.weight, Some(FontWeight::BOLD));
    assert_eq!(
        resolved_tail.foreground,
        Some(crate::face::Color::rgb(0x77, 0x88, 0x99))
    );

    // 4. `(:filtered (:window ffv-param val) SPEC)`: does not match windowless
    //    and leaves `obarray` untouched (read-only `&Context`); setting
    //    `face-filters-always-match` to `t` unwraps it.
    let filtered_win = eval
        .eval_str(r##"'(:filtered (:window ffv-param val) (:foreground "#abcdef"))"##)
        .expect("filtered window");
    let default_fg = FrameFaceView::new(&eval, frame_id, false)
        .resolve_default(&remapping)
        .foreground;
    {
        let view = FrameFaceView::new(&eval, frame_id, false);
        assert_eq!(
            view.resolve_face_values_with_remapping(&[filtered_win], &remapping)
                .foreground,
            default_fg
        );
    }
    assert_eq!(
        eval.eval_str("(get 'ffv-param :filtered)")
            .expect("check obarray not mutated"),
        Value::NIL
    );
    eval.eval_str("(setq face-filters-always-match t)")
        .expect("enable face-filters-always-match");
    {
        let view = FrameFaceView::new(&eval, frame_id, false);
        assert_eq!(
            view.resolve_face_values_with_remapping(&[filtered_win], &remapping)
                .foreground,
            Some(crate::face::Color::rgb(0xab, 0xcd, 0xef))
        );
    }

    // 5. Raw-byte `b':'` prefix on an uninterned non-UTF-8 symbol classifies as
    //    a plist (never as a face list whose cdr would merge `bold`).
    let raw_colon_plist = eval
        .eval_str(r#"(list (make-symbol ":\377") 'bold)"#)
        .expect("raw-byte colon plist");
    let view = FrameFaceView::new(&eval, frame_id, false);
    let resolved_raw = view.resolve_face_values_with_remapping(&[raw_colon_plist], &remapping);
    assert_ne!(
        resolved_raw.weight,
        Some(FontWeight::BOLD),
        "raw-byte `:\\xff` head must classify as Plist, not a face list containing `bold`"
    );
}
