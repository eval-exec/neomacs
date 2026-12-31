use super::*;
use neovm_eval::emacs_core::eval::font_shape::{FontDriver, GstringShapeOutcome, RealizedFaceRef};
use neovm_value::chartab::ct_lookup;
use neovm_value::display_vocab::{FrameId, GlyphTextMetrics};
use std::sync::Arc;

const FONTSET: &str = "-*-info font-*-*-*-*-*-*-*-*-*-*-fontset-infotest";

/// A layout engine that has opened OPENED.
struct Opened(Vec<OpenedFontsetFonts>);

impl FontDriver for Opened {
    fn shape_gstring(&mut self, _: &mut Context, _: Value, _: Value) -> GstringShapeOutcome {
        GstringShapeOutcome::NotShapable
    }

    fn glyph_text_metrics(
        &mut self,
        _: &mut Context,
        _: Value,
        _: u32,
    ) -> Option<GlyphTextMetrics> {
        None
    }

    fn realized_fontset(
        &mut self,
        _: &mut Context,
        _: FrameId,
        _: neovm_edit::emacs_core::display_metrics::WindowId,
        _: i64,
    ) -> Option<RealizedFaceRef> {
        None
    }

    fn opened_fontset_fonts(&mut self, _: &mut Context, _: FrameId) -> Vec<OpenedFontsetFonts> {
        self.0.clone()
    }
}

fn family_registry(family: &str, registry: &str) -> FontsetRenderingSpec {
    FontsetRenderingSpec {
        family: Some(Arc::from(family)),
        registry: Some(Arc::from(registry)),
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        script: None,
        size: None,
    }
}

fn set_font(eval: &mut Context, fontset: Value, target: Value, family: &str) {
    let quoting = eval.effective_text_quoting_style();
    let spec = Value::cons(Value::string(family), Value::string("iso10646-1"));
    set_fontset_font_quoted_with_scripts(
        &fontset, &target, &spec, None, None, None, None, None, quoting,
    )
    .expect("set-fontset-font");
}

/// A graphical context with a fontset that asks for "Alpha" for U+4E00 and for
/// "Beta" for the characters no range has.
fn context() -> Context {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    reset_fontset_registry();
    let frame = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));
    new_fontset(FONTSET, &Value::NIL, None, None, None).expect("new-fontset");
    set_font(
        &mut eval,
        Value::string(FONTSET),
        Value::fixnum(0x4E00),
        "Alpha",
    );
    set_font(&mut eval, Value::string(FONTSET), Value::NIL, "Beta");
    set_font(&mut eval, Value::T, Value::fixnum(0x4E00), "Gamma");
    eval
}

fn info(eval: &mut Context, fontset: Value) -> Value {
    fontset_info(eval, fontset, Value::NIL).expect("fontset-info")
}

fn default_table(table: &Value) -> Value {
    neovm_value::chartab::char_table_extra_slot_value(table, 0).expect("one extra slot")
}

fn shown(value: Value) -> String {
    neovm_eval::emacs_core::print::print_value(&value)
}

#[test]
fn the_table_lists_the_requested_fonts_of_the_fontset_and_of_the_default_one() {
    let mut eval = context();
    let table = info(&mut eval, Value::string(FONTSET));
    assert_eq!(
        shown(ct_lookup(&table, 0x4E00).unwrap()),
        r#"(("-*-Alpha-*-*-*-*-*-*-*-*-*-*-iso10646-1"))"#
    );
    assert_eq!(
        shown(ct_lookup(&table, 0x4E01).unwrap()),
        r#"(("-*-Beta-*-*-*-*-*-*-*-*-*-*-iso10646-1"))"#
    );
    let default = default_table(&table);
    assert!(shown(ct_lookup(&default, 0x4E00).unwrap()).contains("-*-Gamma-*"));

    // The default fontset has no other one behind it.
    let table = info(&mut eval, Value::T);
    assert!(default_table(&table).is_nil());
}

#[test]
fn opened_fonts_follow_the_request_that_opened_them() {
    let mut eval = context();
    let opened = |fontset: Option<&str>, group, family: &str, names: &[&str]| OpenedFontsetFonts {
        fontset: fontset.map(str::to_owned),
        group,
        spec: family_registry(family, "iso10646-1"),
        names: names.iter().map(|name| (*name).to_owned()).collect(),
    };
    let han = Some((0x4E00, 0x4E00));
    use RealizedFontGroupScope::{BaseFallback, BaseSpecific, DefaultSpecific};
    eval.install_frontend_font_driver(Box::new(Opened(vec![
        opened(Some(FONTSET), BaseSpecific(han), "Alpha", &["alpha-12"]),
        // Another face of the same fontset opened the same font again.
        opened(
            Some(FONTSET),
            BaseSpecific(han),
            "Alpha",
            &["alpha-12", "alpha-20"],
        ),
        opened(Some(FONTSET), BaseFallback, "Beta", &["beta-12"]),
        opened(Some(FONTSET), DefaultSpecific(han), "Gamma", &["gamma-12"]),
        opened(None, BaseSpecific(han), "Gamma", &["gamma-30"]),
    ])));

    let table = info(&mut eval, Value::string(FONTSET));
    let at = |table: &Value, ch| shown(ct_lookup(table, ch).unwrap());
    assert!(at(&table, 0x4E00).ends_with(r#" "alpha-12" "alpha-20"))"#));
    assert!(at(&table, 0x4E01).ends_with(r#" "beta-12"))"#));
    // Only what this fontset passed on to the default one.
    let default = default_table(&table);
    let gamma = at(&default, 0x4E00);
    assert!(
        gamma.contains(r#""gamma-12""#) && !gamma.contains("gamma-30"),
        "{gamma}"
    );

    // The default fontset shows the fonts of every realized fontset.
    let gamma = at(&info(&mut eval, Value::T), 0x4E00);
    assert!(gamma.contains(r#""gamma-12" "gamma-30""#), "{gamma}");
}

/// GNU `check_fontset_name` decodes the frame before it looks at the name.
#[test]
fn a_bad_frame_is_refused_before_a_bad_name() {
    let mut eval = context();
    let error = |eval: &mut Context, fontset, frame| {
        let flow = fontset_info(eval, fontset, frame).expect_err("refused");
        match flow.into_kind() {
            neovm_value::error::FlowKind::Signal(signal) => (
                signal.symbol_name().to_owned(),
                shown(Value::list(signal.data.to_vec())),
            ),
            other => panic!("expected a signal, got {other:?}"),
        }
    };
    assert_eq!(
        error(&mut eval, Value::fixnum(5), Value::fixnum(6)),
        (
            "wrong-type-argument".to_owned(),
            "(frame-live-p 6)".to_owned()
        )
    );
    assert_eq!(
        error(&mut eval, Value::fixnum(5), Value::NIL),
        ("wrong-type-argument".to_owned(), "(stringp 5)".to_owned())
    );
    assert_eq!(
        error(&mut eval, Value::string("no-such-fontset"), Value::NIL).0,
        "error"
    );
}

/// GNU `Fnew_fontset` reads `(TARGET . FONT)` as one font, also when FONT is a
/// `(FAMILY . REGISTRY)` pair, and a later definition of the same fontset
/// keeps the fallback fonts.
#[test]
fn new_fontset_reads_a_pair_as_one_font_and_keeps_the_fallback() {
    let mut eval = context();
    let pair = Value::cons(Value::string("Pair"), Value::string("iso10646-1"));
    let rule = Value::cons(Value::fixnum(0x4E02), pair);
    new_fontset(FONTSET, &Value::list(vec![rule]), None, None, None).expect("new-fontset");
    let table = info(&mut eval, Value::string(FONTSET));
    assert_eq!(
        shown(ct_lookup(&table, 0x4E02).unwrap()),
        r#"(("-*-Pair-*-*-*-*-*-*-*-*-*-*-iso10646-1"))"#
    );
    // U+4E00 had "Alpha" before; now the fallback serves it.
    assert_eq!(
        shown(ct_lookup(&table, 0x4E00).unwrap()),
        r#"(("-*-Beta-*-*-*-*-*-*-*-*-*-*-iso10646-1"))"#
    );

    new_fontset(FONTSET, &Value::fixnum(1), None, None, None).expect_err("not a list");
}

/// The first font of a charset with ASCII characters serves them too; an
/// appended one does not (GNU `set_fontset_font`, `src/fontset.c`).
#[test]
fn an_appended_charset_font_leaves_ascii_alone() {
    let mut eval = context();
    let append = |family: &str| {
        set_fontset_font(
            &Value::string(FONTSET),
            &Value::symbol("iso-8859-1"),
            &Value::string(family),
            Some(&Value::symbol("append")),
            None,
            None,
            None,
        )
        .expect("set-fontset-font")
    };
    assert!(append("First").is_some(), "the ASCII font changed");
    assert!(append("Second").is_none(), "the ASCII font stays");
    let table = info(&mut eval, Value::string(FONTSET));
    let ascii = shown(ct_lookup(&table, 'a' as i64).unwrap());
    assert!(
        ascii.contains("First") && !ascii.contains("Second"),
        "{ascii}"
    );
    let latin = shown(ct_lookup(&table, 0xE9).unwrap());
    assert!(
        latin.contains("First") && latin.contains("Second"),
        "{latin}"
    );
}
