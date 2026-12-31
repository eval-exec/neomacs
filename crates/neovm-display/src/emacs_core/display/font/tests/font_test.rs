use super::*;
use neovm_value::error::{FlowKind, FlowRef, FlowResultExt as _};
#[path = "system_font_test.rs"]
mod system_font_test;
use crate::emacs_core::display_host::{AvailableFontFamilyName, FontResolveRequest, FrameFontSize};
use crate::emacs_core::xfaces::*;
use crate::window::FrameId;
use neovm_edit::buffer::{Buffer, CharPos0};
use neovm_eval::emacs_core::eval::{
    Context, DisplayHost, FontEntityMetricsRequest, FontOtfCapability, FontPxProbeResult,
    FontSpecResolveRequest, GuiFrameHostRequest, ResolvedFontEntityMetrics, ResolvedFontMatch,
    ResolvedFontSpecMatch,
};
use neovm_value::heap_types::LispString;
use neovm_value::value::ValueKind;
use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

/// Test-only [`FontDriver`] stub built from optional per-method closures.
/// Production drivers must implement every method on [`FontDriver`] directly.
#[allow(clippy::type_complexity)]
#[derive(Default)]
struct StubFontDriver {
    shape: Option<Box<dyn FnMut(&mut Context, Value, Value) -> GstringShapeOutcome>>,
    metrics:
        Option<Box<dyn FnMut(Value, u32) -> Option<neovm_value::display_vocab::GlyphTextMetrics>>>,
    realized: Option<
        Box<
            dyn FnMut(
                &mut Context,
                FrameId,
                neovm_edit::emacs_core::display_metrics::WindowId,
                i64,
            )
                -> Option<neovm_eval::emacs_core::eval::font_shape::RealizedFaceRef>,
        >,
    >,
}

impl StubFontDriver {
    fn shape(
        f: impl FnMut(&mut Context, Value, Value) -> GstringShapeOutcome + 'static,
    ) -> Box<dyn FontDriver> {
        Box::new(Self {
            shape: Some(Box::new(f)),
            ..Self::default()
        })
    }

    fn realized_fontset(
        f: impl FnMut(
            &mut Context,
            FrameId,
            neovm_edit::emacs_core::display_metrics::WindowId,
            i64,
        ) -> Option<neovm_eval::emacs_core::eval::font_shape::RealizedFaceRef>
        + 'static,
    ) -> Box<dyn FontDriver> {
        Box::new(Self {
            realized: Some(Box::new(f)),
            ..Self::default()
        })
    }
}

impl FontDriver for StubFontDriver {
    fn shape_gstring(
        &mut self,
        eval: &mut Context,
        gstring: Value,
        direction: Value,
    ) -> GstringShapeOutcome {
        match self.shape.as_mut() {
            Some(f) => f(eval, gstring, direction),
            None => GstringShapeOutcome::NotShapable,
        }
    }

    fn glyph_text_metrics(
        &mut self,
        _eval: &mut Context,
        font: Value,
        ch: u32,
    ) -> Option<neovm_value::display_vocab::GlyphTextMetrics> {
        self.metrics.as_mut().and_then(|f| f(font, ch))
    }

    fn realized_fontset(
        &mut self,
        eval: &mut Context,
        frame_id: FrameId,
        window_id: neovm_edit::emacs_core::display_metrics::WindowId,
        lisp_pos: i64,
    ) -> Option<neovm_eval::emacs_core::eval::font_shape::RealizedFaceRef> {
        self.realized
            .as_mut()
            .and_then(|f| f(eval, frame_id, window_id, lisp_pos))
    }

    fn opened_fontset_fonts(
        &mut self,
        _eval: &mut Context,
        _frame_id: FrameId,
    ) -> Vec<crate::emacs_core::fontset::OpenedFontsetFonts> {
        Vec::new()
    }
}

#[test]
fn cached_font_name_spelling_preserves_bytes_and_drops_intervals() {
    let cases = [
        LispString::from_utf8("font-字-é"),
        LispString::from_unibyte(vec![0xff, b'A']),
        LispString::from_utf8("font-ascii"),
        LispString::from_unibyte(b"font-ascii".to_vec()),
    ];
    for mut original in cases {
        let _ = original.intervals_mut();
        assert!(original.has_intervals());
        let spelling = FontNameSpelling::from(&original);
        let reconstructed = spelling.to_lisp_string();
        assert_eq!(reconstructed.as_bytes(), original.as_bytes());
        assert_eq!(reconstructed.is_multibyte(), original.is_multibyte());
        assert!(!reconstructed.has_intervals());
    }

    assert_ne!(
        FontNameSpelling::from(&LispString::from_utf8("same")),
        FontNameSpelling::from(&LispString::from_unibyte(b"same".to_vec()))
    );
}

fn call_face_font(args: impl FnOnce() -> Vec<Value>) -> EvalResult {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let args = args();
    builtin_face_font(&mut eval, &args)
}

macro_rules! call_font_builtin {
    ($builtin:ident, $args:expr) => {{
        let mut eval = Context::new(crate::test_utils::unit_runtime());
        let args = $args;
        $builtin(&mut eval, &args)
    }};
}

fn ensure_selected_gui_frame(eval: &mut Context) -> FrameId {
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(eval);
    let frame = eval
        .frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame");
    frame.set_window_system(Some(Value::symbol("neo")));
    frame_id
}

fn resolved_font_match(
    family: &str,
    file: Option<&str>,
    postscript_name: Option<&str>,
    glyph_code: Option<u32>,
    metrics: FontPxProbeResult,
    capability: Option<FontOtfCapability>,
) -> ResolvedFontMatch {
    ResolvedFontMatch {
        font: neovm_eval::emacs_core::eval::test_resolved_opened_font(
            family,
            None,
            file,
            FontWeight::NORMAL,
            FontSlant::Normal,
            FontWidth::Normal,
            postscript_name,
            metrics,
            capability,
        ),
        glyph_code,
    }
}

fn buffer_char_pos_to_byte(buffer: &Buffer, char_pos: usize) -> usize {
    buffer
        .char_pos_to_emacs_byte_pos_clamped(CharPos0::new(char_pos))
        .get()
}

#[test]
fn raw_context_does_not_prebind_x_color_aliases() {
    crate::test_utils::init_test_tracing();
    let eval = Context::new(crate::test_utils::unit_runtime());
    for name in ["x-defined-colors", "x-color-defined-p", "x-color-values"] {
        assert!(
            eval.obarray_view().symbol_function(name).is_none(),
            "{name} should come from GNU faces.el, not Context::new",
        );
    }
}

#[test]
fn named_font_string_parses_fractional_point_size() {
    crate::test_utils::init_test_tracing();
    let request = frame_font_request_from_named_font_string("CaskaydiaCove NF-10.5")
        .expect("font name should parse");
    assert_eq!(
        request
            .face()
            .family
            .as_ref()
            .and_then(|family| family.as_utf8_str()),
        Some("CaskaydiaCove NF")
    );
    assert_eq!(
        request.size(),
        FrameFontSize::points(10.5).expect("representable point size")
    );
}

#[test]
fn named_font_string_requires_a_representable_positive_point_size() {
    crate::test_utils::init_test_tracing();
    let below_precision =
        frame_font_request_from_named_font_string("Example-0.01").expect("font name should parse");
    assert_eq!(
        below_precision
            .face()
            .family
            .as_ref()
            .and_then(|family| family.as_utf8_str()),
        // GNU parses the family independently of whether the requested size
        // can be represented by the frame's tenth-point sizing contract.
        Some("Example")
    );
    assert_eq!(below_precision.size(), FrameFontSize::Default);

    let minimum =
        frame_font_request_from_named_font_string("Example-0.1").expect("font name should parse");
    assert_eq!(
        minimum
            .face()
            .family
            .as_ref()
            .and_then(|family| family.as_utf8_str()),
        Some("Example")
    );
    assert_eq!(
        minimum.size(),
        FrameFontSize::points(0.1).expect("minimum point size")
    );
}

#[test]
fn gnu_faces_el_defines_x_color_aliases() {
    crate::test_utils::init_test_tracing();
    let source = fs::read_to_string(crate::test_utils::workspace_root().join("lisp/faces.el"))
        .expect("read faces.el");
    assert!(
        source.contains(
            "(define-obsolete-function-alias 'x-defined-colors #'defined-colors \"30.1\")"
        ),
        "GNU faces.el should own the x-defined-colors alias",
    );
    assert!(
        source.contains(
            "(define-obsolete-function-alias 'x-color-defined-p #'color-defined-p \"30.1\")"
        ),
        "GNU faces.el should own the x-color-defined-p alias",
    );
    assert!(
        source.contains("(define-obsolete-function-alias 'x-color-values #'color-values \"30.1\")"),
        "GNU faces.el should own the x-color-values alias",
    );
}

#[test]
fn context_prebinds_gnu_font_style_tables() {
    crate::test_utils::init_test_tracing();
    let eval = Context::new(crate::test_utils::unit_runtime());

    let weight_table = eval
        .obarray_view()
        .symbol_value_copied("font-weight-table")
        .expect("font-weight-table");
    let rows = weight_table.as_vector_data().expect("weight table vector");
    assert_eq!(rows.len(), 11);
    let ultra_light_val = rows.at(1);
    let ultra_light = ultra_light_val.as_vector_data().expect("weight row");
    assert_eq!(ultra_light.at(0), Value::fixnum(40));
    assert_eq!(ultra_light.at(1).as_bare_symbol_name(), Some("ultra-light"));
    assert_eq!(ultra_light.at(4).as_bare_symbol_name(), Some("extralight"));

    let slant_table = eval
        .obarray_view()
        .symbol_value_copied("font-slant-table")
        .expect("font-slant-table");
    let rows = slant_table.as_vector_data().expect("slant table vector");
    assert_eq!(rows.len(), 5);
    let normal_val = rows.at(2);
    let normal = normal_val.as_vector_data().expect("slant row");
    assert_eq!(normal.at(0), Value::fixnum(100));
    assert_eq!(normal.at(1).as_bare_symbol_name(), Some("normal"));
    assert_eq!(normal.at(3).as_bare_symbol_name(), Some("unspecified"));

    let width_table = eval
        .obarray_view()
        .symbol_value_copied("font-width-table")
        .expect("font-width-table");
    let rows = width_table.as_vector_data().expect("width table vector");
    assert_eq!(rows.len(), 9);
    let normal_val = rows.at(4);
    let normal = normal_val.as_vector_data().expect("width row");
    assert_eq!(normal.at(0), Value::fixnum(100));
    assert_eq!(normal.at(1).as_bare_symbol_name(), Some("normal"));
    assert_eq!(normal.at(4).as_bare_symbol_name(), Some("unspecified"));
}

#[test]
fn font_spacing_codes_match_gnu_font_spacing() {
    crate::test_utils::init_test_tracing();

    let cases = [
        (FontSpacing::Proportional, 0, "p"),
        (FontSpacing::Dual, 90, "d"),
        (FontSpacing::Mono, 100, "m"),
        (FontSpacing::Charcell, 110, "c"),
    ];

    for (spacing, code, symbol) in cases {
        assert_eq!(spacing.gnu_code(), code);
        assert_eq!(FontSpacing::from_gnu_code(i64::from(code)), Some(spacing));
        assert_eq!(FontSpacing::from_symbol_name(symbol), Some(spacing));
        assert_eq!(
            FontSpacing::from_symbol_name(&symbol.to_ascii_uppercase()),
            Some(spacing)
        );
    }

    assert_eq!(FontSpacing::from_gnu_code(1), None);
    assert_eq!(FontSpacing::from_gnu_code(111), None);
    assert_eq!(FontSpacing::from_symbol_name("proportional"), None);
    assert_eq!(FontSpacing::from_symbol_name("dual"), None);
    assert_eq!(FontSpacing::from_symbol_name("mono"), None);
    assert_eq!(FontSpacing::from_symbol_name("charcell"), None);
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(0), Some("p"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(1), Some("d"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(89), Some("d"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(90), Some("d"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(91), Some("m"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(99), Some("m"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(100), Some("m"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(101), Some("c"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(109), Some("c"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(110), Some("c"));
    assert_eq!(FontSpacing::xlfd_letter_for_gnu_code(111), None);
}

#[test]
fn font_spec_spacing_symbols_normalize_to_gnu_codes() {
    crate::test_utils::init_test_tracing();

    for (symbol, expected) in [("p", 0), ("d", 90), ("m", 100), ("c", 110)] {
        let spec = font_spec(&[Value::keyword("spacing"), Value::symbol(symbol)])
            .expect("font-spec accepts spacing symbol");
        assert_eq!(
            font_get(&[spec, Value::keyword("spacing")]).unwrap(),
            Value::fixnum(expected)
        );
    }

    let spec = font_spec(&[Value::keyword("spacing"), Value::fixnum(109)])
        .expect("GNU accepts non-negative spacing fixnums through charcell");
    assert_eq!(
        font_get(&[spec, Value::keyword("spacing")]).unwrap(),
        Value::fixnum(109)
    );

    assert!(font_spec(&[Value::keyword("spacing"), Value::fixnum(111)]).is_err());
    assert!(font_spec(&[Value::keyword("spacing"), Value::symbol("mono")]).is_err());
    assert!(font_spec(&[Value::keyword("spacing"), Value::symbol("proportional")]).is_err());
}

#[test]
fn gnu_font_style_tables_are_constant_symbols() {
    crate::test_utils::init_test_tracing();
    let eval = Context::new(crate::test_utils::unit_runtime());
    for name in ["font-weight-table", "font-slant-table", "font-width-table"] {
        assert!(
            eval.obarray_view().is_constant(name),
            "{name} should be constant"
        );
    }
    assert!(!eval.obarray_view().is_constant("font-log"));
    assert_eq!(
        eval.obarray_view()
            .symbol_value_copied("font-log")
            .expect("font-log"),
        Value::T
    );
}

// -----------------------------------------------------------------------
// Font builtins
// -----------------------------------------------------------------------

#[test]
fn font_c_pure_primitives_validate_and_project_font_values() {
    crate::test_utils::init_test_tracing();
    let font_object = build_font_object(&RuntimeFace::new("default"));
    let font_spec = Value::make_empty_font_spec();

    assert!(
        font_face_attributes(&[font_object, Value::NIL])
            .expect("empty font-object attributes")
            .is_nil()
    );

    let named = font_face_attributes(&[Value::string("Monospace-10"), Value::NIL])
        .expect("named font attributes");
    let items = list_to_vec(&named).expect("attribute plist");
    assert_eq!(items.len(), 4);
    assert!(items[0].is_bare_symbol_named(":family"));
    assert_eq!(items[1].as_utf8_str(), Some("Monospace"));
    assert!(items[2].is_bare_symbol_named(":height"));
    assert_eq!(items[3], Value::fixnum(100));

    // font-get-glyphs is context-dependent: GNU rejects a buffer region
    // starting at zero. Its registered main/worker route and exact error are
    // covered in window_cmds/tests/font_host_route_test.rs.
    assert_eq!(
        font_has_char_p(
            &mut Context::new(crate::test_utils::unit_runtime()),
            &[font_spec, Value::fixnum('a' as i64)]
        )
        .expect("font-has-char-p"),
        Value::NIL
    );

    let err = call_font_match_p(vec![Value::NIL, font_spec]).unwrap_err();
    assert!(
        if matches!(err.kind(), FlowRef::Signal(sig) if sig.symbol_name() == "wrong-type-argument")
        {
            drop(err);
            true
        } else {
            false
        }
    );
}

#[derive(Default)]
struct FontAtDisplayHost {
    matched: Option<ResolvedFontMatch>,
    metrics: Option<FontPxProbeResult>,
    capability: Option<FontOtfCapability>,
    /// When set, only this character resolves. `None` keeps the `好` host.
    match_char: Option<u32>,
}

impl DisplayHost for FontAtDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_font_for_char(
        &mut self,
        request: FontResolveRequest,
    ) -> Result<Option<ResolvedFontMatch>, String> {
        let wanted = self.match_char.unwrap_or(u32::from('好'));
        if request.character
            == neovm_value::emacs_char::EmacsChar::from_code(wanted).expect("test character")
        {
            Ok(self.matched.clone())
        } else {
            Ok(None)
        }
    }

    fn probe_font_px_metrics(
        &mut self,
        _file: &str,
        _face_index: u32,
        _pixel_size: u32,
        _wght: Option<f32>,
    ) -> Result<Option<FontPxProbeResult>, String> {
        Ok(self.metrics)
    }

    fn font_otf_capability(
        &mut self,
        _file: &str,
        _face_index: u32,
    ) -> Result<Option<std::sync::Arc<FontOtfCapability>>, String> {
        Ok(self.capability.clone().map(std::sync::Arc::new))
    }
}

struct CapturingFontAtDisplayHost {
    last_request: Rc<RefCell<Option<FontResolveRequest>>>,
}

impl DisplayHost for CapturingFontAtDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_font_for_char(
        &mut self,
        request: FontResolveRequest,
    ) -> Result<Option<ResolvedFontMatch>, String> {
        *self.last_request.borrow_mut() = Some(request);
        Ok(None)
    }
}

struct SymbolPolicyCapturingHost {
    published: Rc<RefCell<Vec<(bool, Option<Value>)>>>,
}

impl DisplayHost for SymbolPolicyCapturingHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn synchronize_symbol_font_policy(
        &mut self,
        use_primary_font: bool,
        char_script_table: Option<Value>,
    ) {
        self.published
            .borrow_mut()
            .push((use_primary_font, char_script_table));
    }

    fn resolve_font_for_char(
        &mut self,
        _request: FontResolveRequest,
    ) -> Result<Option<ResolvedFontMatch>, String> {
        Ok(None)
    }
}

struct CapturingFindFontDisplayHost {
    last_request: Rc<RefCell<Option<FontSpecResolveRequest>>>,
    matched: Option<ResolvedFontSpecMatch>,
}

/// A Thin-only catalog: listing respects styles, opening may substitute.
struct ThinOnlyDisplayHost(CapturingFindFontDisplayHost);

impl DisplayHost for ThinOnlyDisplayHost {
    fn realize_gui_frame(&mut self, request: GuiFrameHostRequest) -> Result<(), String> {
        self.0.realize_gui_frame(request)
    }

    fn resize_gui_frame(&mut self, request: GuiFrameHostRequest) -> Result<(), String> {
        self.0.resize_gui_frame(request)
    }

    fn resolve_font_for_spec(
        &mut self,
        request: FontSpecResolveRequest,
    ) -> Result<Option<ResolvedFontSpecMatch>, String> {
        if request.selection == neovm_eval::emacs_core::eval::FontSpecSelection::Enumerate
            && request
                .weight
                .is_some_and(|weight| weight != FontWeight::THIN)
        {
            return Ok(None);
        }
        self.0.resolve_font_for_spec(request)
    }

    fn probe_font_entity_metrics(
        &mut self,
        request: FontEntityMetricsRequest,
    ) -> Result<Option<ResolvedFontEntityMetrics>, String> {
        self.0.probe_font_entity_metrics(request)
    }
}

#[test]
fn named_font_info_opens_thin_only_family_without_weakening_find_font() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(ThinOnlyDisplayHost(
        CapturingFindFontDisplayHost {
            last_request: Rc::new(RefCell::new(None)),
            matched: Some(ResolvedFontSpecMatch {
                coverage_handle: None,
                driver: None,
                foundry: None,
                family: LispString::from_utf8("Thin Only Mono"),
                registry: Some(LispString::from_utf8("iso10646-1")),
                file: None,
                weight: Some(FontWeight::THIN),
                slant: Some(FontSlant::Normal),
                width: Some(crate::face::FontWidth::Normal),
                spacing: Some(100),
                postscript_name: Some(LispString::from_utf8("ThinOnlyMono-Thin")),
                size: None,
            }),
        },
    )));
    let spec = font_spec(&[
        Value::keyword("family"),
        Value::string("Thin Only Mono"),
        Value::keyword("weight"),
        Value::symbol("normal"),
    ])
    .unwrap();
    assert!(find_font(&mut eval, &[spec]).unwrap().is_nil());
    let info = font_info(&mut eval, &[Value::string("Thin Only Mono-14")]).unwrap();
    let fields = info
        .as_vector_data()
        .expect("named opening must substitute the available Thin face");
    assert_eq!(fields.len(), 14);
    assert!(fields.at(3).as_int().is_some_and(|height| height > 0));
}

struct NativeFontEntityDisplayHost {
    request: Rc<RefCell<Option<FontEntityMetricsRequest>>>,
    result: ResolvedFontEntityMetrics,
}

struct FontFamilyListDisplayHost {
    requested_frame: Rc<RefCell<Option<FrameId>>>,
    families: Vec<AvailableFontFamilyName>,
}

impl DisplayHost for FontFamilyListDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn list_font_families(
        &mut self,
        frame_id: FrameId,
        _drivers: &[neovm_value::font_driver::FontDriverKind],
    ) -> Result<Vec<AvailableFontFamilyName>, String> {
        *self.requested_frame.borrow_mut() = Some(frame_id);
        Ok(self.families.clone())
    }
}

impl DisplayHost for CapturingFindFontDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_font_for_spec(
        &mut self,
        request: FontSpecResolveRequest,
    ) -> Result<Option<ResolvedFontSpecMatch>, String> {
        *self.last_request.borrow_mut() = Some(request);
        Ok(self.matched.clone())
    }

    fn probe_font_entity_metrics(
        &mut self,
        _request: FontEntityMetricsRequest,
    ) -> Result<Option<ResolvedFontEntityMetrics>, String> {
        // This host advertises a synthetic native entity, not a real file.
        // Supply its opening capability explicitly: font-info must never
        // fabricate frame metrics when a backend cannot open an entity.
        Ok(self
            .matched
            .as_ref()
            .map(|matched| ResolvedFontEntityMetrics {
                driver_pixel_size: neovm_eval::emacs_core::eval::DriverPixelSize::opened_strike(1),
                metrics: FontPxProbeResult {
                    pixel_size: 1,
                    height: 2,
                    ascent: 1,
                    descent: 1,
                    max_width: 1,
                    space_width: 1,
                    average_width: 1,
                },
                file: matched.file.clone(),
                capability: None,
            }))
    }
}

impl DisplayHost for NativeFontEntityDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn probe_font_entity_metrics(
        &mut self,
        request: FontEntityMetricsRequest,
    ) -> Result<Option<ResolvedFontEntityMetrics>, String> {
        *self.request.borrow_mut() = Some(request);
        Ok(Some(self.result.clone()))
    }
}

#[test]
fn fontp_on_non_font() {
    crate::test_utils::init_test_tracing();
    assert!(fontp(&[Value::fixnum(42)]).unwrap().is_nil());
    assert!(fontp(&[Value::string("hello")]).unwrap().is_nil());
}

#[test]
fn font_spec_basic() {
    crate::test_utils::init_test_tracing();
    let spec = font_spec(&[
        Value::keyword("family"),
        Value::string("Monospace"),
        Value::keyword("size"),
        Value::fixnum(12),
    ])
    .unwrap();
    assert!(is_font_spec(&spec));
    assert!(fontp(&[spec]).unwrap().is_truthy());
}

#[test]
fn font_info_opens_a_native_entity_without_a_file() {
    crate::test_utils::init_test_tracing();
    let request = Rc::new(RefCell::new(None));
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(NativeFontEntityDisplayHost {
        request: Rc::clone(&request),
        result: ResolvedFontEntityMetrics {
            driver_pixel_size: neovm_eval::emacs_core::eval::DriverPixelSize::opened_strike(1),
            metrics: FontPxProbeResult {
                pixel_size: 1,
                height: 2,
                ascent: 1,
                descent: 1,
                max_width: 1,
                space_width: 1,
                average_width: 1,
            },
            file: None,
            capability: None,
        },
    }));
    let entity = build_font_entity_for_spec_match(&ResolvedFontSpecMatch {
        coverage_handle: None,
        driver: None,
        foundry: None,
        family: LispString::from_utf8("Menlo"),
        registry: Some(LispString::from_utf8("iso10646-1")),
        file: None,
        weight: Some(FontWeight::NORMAL),
        slant: Some(FontSlant::Normal),
        width: Some(crate::face::FontWidth::Normal),
        spacing: Some(100),
        postscript_name: Some(LispString::from_utf8("Menlo-Regular")),
        size: None,
    });

    let info = font_info(&mut eval, &[entity]).expect("font-info result");
    let values = info
        .as_vector_data()
        .expect("native entity must produce a font-info vector");
    assert_eq!(values.at(2).as_int(), Some(1));
    assert_eq!(values.at(3).as_int(), Some(2));
    assert!(values.at(12).is_nil());

    let request = request.borrow();
    let request = request.as_ref().expect("native entity probe request");
    assert_eq!(
        request.family.as_ref().and_then(LispString::as_utf8_str),
        Some("Menlo")
    );
    assert_eq!(
        request
            .postscript_name
            .as_ref()
            .and_then(LispString::as_utf8_str),
        Some("Menlo-Regular")
    );
}

#[test]
fn find_font_eval_requests_exact_registry_match_from_display_host() {
    crate::test_utils::init_test_tracing();
    let last_request = Rc::new(RefCell::new(None));
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(CapturingFindFontDisplayHost {
        last_request: Rc::clone(&last_request),
        matched: Some(ResolvedFontSpecMatch {
            coverage_handle: None,
            driver: None,
            foundry: None,
            family: LispString::from_utf8("Noto Sans Mono CJK SC"),
            registry: Some(LispString::from_utf8("iso10646-1")),
            file: Some(LispString::from_utf8("/tmp/NotoSansMonoCJKsc-Regular.otf")),
            weight: Some(FontWeight::NORMAL),
            slant: Some(FontSlant::Normal),
            width: Some(crate::face::FontWidth::Normal),
            spacing: None,
            postscript_name: Some(LispString::from_utf8("NotoSansMonoCJKsc-Regular")),
            size: None,
        }),
    }));

    let spec = font_spec(&[
        Value::keyword("registry"),
        Value::string("gb2312.1980-0"),
        Value::keyword("weight"),
        Value::symbol("normal"),
        Value::keyword("width"),
        Value::symbol("expanded"),
    ])
    .unwrap();
    let font = find_font(&mut eval, &[spec]).unwrap();

    assert_eq!(
        font_get(&[font, Value::keyword("family")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("Noto Sans Mono CJK SC")
    );
    assert_eq!(
        font_get(&[font, Value::keyword("registry")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("iso10646-1")
    );
    // GNU `Ffont_get` on a `font-entity` returns `nil` for `:file` unless a
    // custom `:file` extra was explicitly set via `font-put`; the backing file
    // path is exposed via `font-info` element 12.
    assert!(font_get(&[font, Value::keyword("file")]).unwrap().is_nil());
    assert!(
        fontp(&[font, Value::symbol("font-entity")])
            .unwrap()
            .is_truthy()
    );
    let info = font_info(&mut eval, &[font]).unwrap();
    let values = info.as_vector_data().expect("font info vector");
    assert_eq!(values.at(2).as_int(), Some(1));
    assert_eq!(values.at(3).as_int(), Some(2));
    assert_eq!(
        values.at(12).as_utf8_str(),
        Some("/tmp/NotoSansMonoCJKsc-Regular.otf")
    );

    let request = last_request
        .borrow()
        .clone()
        .expect("display host should capture find-font request");
    assert_eq!(
        request.registry,
        Some(LispString::from_utf8("gb2312.1980-0"))
    );
    assert_eq!(request.family, None);
    assert_eq!(request.weight, Some(FontWeight::NORMAL));
    assert_eq!(request.width, Some(crate::face::FontWidth::Expanded));
}

#[test]
fn find_font_eval_returns_gnu_canonical_ultra_light_weight_symbol() {
    crate::test_utils::init_test_tracing();
    let last_request = Rc::new(RefCell::new(None));
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    // Font drivers exist only on window-system frames.
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(CapturingFindFontDisplayHost {
        last_request: Rc::clone(&last_request),
        matched: Some(ResolvedFontSpecMatch {
            coverage_handle: None,
            driver: None,
            foundry: None,
            family: LispString::from_utf8("JetBrains Mono"),
            registry: Some(LispString::from_utf8("iso10646-1")),
            file: None,
            weight: Some(FontWeight::ULTRA_LIGHT),
            slant: Some(FontSlant::Normal),
            width: Some(crate::face::FontWidth::Normal),
            spacing: Some(100),
            postscript_name: None,
            size: None,
        }),
    }));

    let spec = font_spec(&[Value::keyword("family"), Value::string("JetBrains Mono")]).unwrap();
    let font = find_font(&mut eval, &[spec]).unwrap();

    assert_eq!(
        font_get(&[font, Value::keyword("weight")]).unwrap(),
        Value::symbol("ultra-light")
    );
}

#[test]
fn font_spec_odd_args_error() {
    crate::test_utils::init_test_tracing();
    let result = font_spec(&[Value::keyword("family")]);
    assert!(result.is_err());
}

#[test]
fn font_spec_rejects_numeric_weight_like_gnu() {
    crate::test_utils::init_test_tracing();
    let encoded_thin = font_spec(&[Value::keyword("weight"), Value::fixnum(0)]).unwrap();
    assert_eq!(
        font_get(&[encoded_thin, Value::keyword("weight")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("thin")
    );

    let result = font_spec(&[Value::keyword("weight"), Value::fixnum(700)]);
    assert!(result.is_err());
}

#[test]
fn font_spec_style_symbols_casefold_and_preserve_aliases_like_gnu() {
    crate::test_utils::init_test_tracing();

    let spec = font_spec(&[
        Value::keyword("weight"),
        Value::symbol("BOLD"),
        Value::keyword("slant"),
        Value::symbol("ITALIC"),
        Value::keyword("width"),
        Value::symbol("EXTRA-EXPANDED"),
    ])
    .unwrap();
    assert_eq!(
        font_get(&[spec, Value::keyword("weight")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("bold")
    );
    assert_eq!(
        font_get(&[spec, Value::keyword("slant")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("italic")
    );
    assert_eq!(
        font_get(&[spec, Value::keyword("width")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("extra-expanded")
    );

    let alias_spec = font_spec(&[
        Value::keyword("weight"),
        Value::symbol("EXTRABOLD"),
        Value::keyword("slant"),
        Value::symbol("OT"),
        Value::keyword("width"),
        Value::symbol("WIDE"),
    ])
    .unwrap();
    assert_eq!(
        font_get(&[alias_spec, Value::keyword("weight")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("extrabold")
    );
    assert_eq!(
        font_get(&[alias_spec, Value::keyword("slant")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("ot")
    );
    assert_eq!(
        font_get(&[alias_spec, Value::keyword("width")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("wide")
    );

    // GNU `Ffont_put` (`src/font.c:4391`) always returns the original VAL,
    // while `font-get` returns the normalized alias symbol.
    let put = font_put(&[spec, Value::keyword("weight"), Value::symbol("EXTRABOLD")]).unwrap();
    assert_eq!(put.as_bare_symbol_name(), Some("EXTRABOLD"));
    assert_eq!(
        font_get(&[spec, Value::keyword("weight")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("extrabold")
    );

    assert!(font_spec(&[Value::keyword("slant"), Value::symbol("roman")]).is_err());
}

#[test]
fn font_get_and_put() {
    crate::test_utils::init_test_tracing();
    let spec = font_spec(&[Value::keyword("family"), Value::string("Monospace")]).unwrap();

    // Get existing property.
    let family = font_get(&[spec, Value::keyword("family")]).unwrap();
    assert_eq!(family.as_bare_symbol_name(), Some("Monospace"));

    // Get missing property.
    let missing = font_get(&[spec, Value::keyword("size")]).unwrap();
    assert!(missing.is_nil());

    // Put returns VAL and mutates the original spec.
    let put_size = font_put(&[spec, Value::keyword("size"), Value::fixnum(14)]).unwrap();
    assert_eq!(put_size.as_int(), Some(14));
    let size = font_get(&[spec, Value::keyword("size")]).unwrap();
    assert_eq!(size.as_int(), Some(14));

    // Overwrite existing property: GNU `Ffont_put` returns original VAL
    // ("Serif"), while `font-get` returns the interned symbol `Serif`.
    let put_family = font_put(&[spec, Value::keyword("family"), Value::string("Serif")]).unwrap();
    assert_eq!(put_family.as_utf8_str(), Some("Serif"));
    let family2 = font_get(&[spec, Value::keyword("family")]).unwrap();
    assert_eq!(family2.as_bare_symbol_name(), Some("Serif"));
}

#[test]
fn font_get_symbol_key() {
    crate::test_utils::init_test_tracing();
    // Symbol key does not match keyword storage.
    let spec = font_spec(&[Value::keyword("weight"), Value::symbol("bold")]).unwrap();
    let weight = font_get(&[spec, Value::symbol("weight")]).unwrap();
    assert!(weight.is_nil());
}

#[test]
fn font_get_keyword_with_colon_matches_keyword_storage_without_colon() {
    crate::test_utils::init_test_tracing();
    let _eval = Context::new(crate::test_utils::unit_runtime());
    let mut face = RuntimeFace::new("default");
    face.family = Some(Value::string("Hack"));
    let font = build_font_object_with_pixel_size(&face, Some(27));
    let family = font_get(&[font, Value::keyword(":family")]).unwrap();
    let size = font_get(&[font, Value::keyword(":size")]).unwrap();
    assert_eq!(family.as_bare_symbol_name(), Some("Hack"));
    assert_eq!(size.as_int(), Some(27));
}

#[test]
fn font_get_non_symbol_property_errors() {
    crate::test_utils::init_test_tracing();
    let spec = font_spec(&[Value::keyword("weight"), Value::symbol("bold")]).unwrap();
    let result = font_get(&[spec, Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn font_get_non_vector() {
    crate::test_utils::init_test_tracing();
    // font-get on a non-font value signals wrong-type-argument.
    let result = font_get(&[Value::fixnum(42), Value::keyword("family")]);
    assert!(result.is_err());
}

#[test]
fn list_fonts_returns_list_or_nil() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(list_fonts, vec![Value::make_empty_font_spec()]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn list_fonts_rejects_non_font_spec() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(list_fonts, vec![Value::NIL]);
    assert!(result.is_err());
}

#[test]
fn eval_list_fonts_accepts_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let result = list_fonts(
        &mut eval,
        &[Value::make_empty_font_spec(), Value::make_frame(frame_id)],
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn find_font_returns_nil_for_font_spec() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(find_font, vec![Value::make_empty_font_spec()]);
    assert!(result.is_ok());
    assert!(result.unwrap().is_nil());
}

#[test]
fn find_font_rejects_non_font_spec() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(find_font, vec![Value::NIL]);
    assert!(result.is_err());
}

#[test]
fn eval_find_font_accepts_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let result = find_font(
        &mut eval,
        &[Value::make_empty_font_spec(), Value::make_frame(frame_id)],
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn clear_font_cache_returns_nil() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert!(clear_font_cache(&mut eval, &[]).unwrap().is_nil());
}

#[test]
fn clear_font_cache_rejects_arity() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    assert!(clear_font_cache(&mut eval, &[Value::NIL]).is_err());
}

#[test]
fn font_info_separates_frame_sizes_handles_nonexistent_isolates_mutation_and_clears_host_cache() {
    struct FontInfoAuditHost {
        clear_calls: Rc<RefCell<usize>>,
        probe_sizes: Rc<RefCell<Vec<FontOpeningSize>>>,
        matched: Option<ResolvedFontSpecMatch>,
    }

    impl DisplayHost for FontInfoAuditHost {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resolve_font_for_spec(
            &mut self,
            request: FontSpecResolveRequest,
        ) -> Result<Option<ResolvedFontSpecMatch>, String> {
            let family = request.family.as_ref().and_then(LispString::as_utf8_str);
            if family == Some("NoSuchFont") {
                return Ok(None);
            }
            Ok(self.matched.clone())
        }

        fn probe_font_entity_metrics(
            &mut self,
            request: FontEntityMetricsRequest,
        ) -> Result<Option<ResolvedFontEntityMetrics>, String> {
            self.probe_sizes.borrow_mut().push(request.size);
            let px = match request.size {
                FontOpeningSize::NamedDefault {
                    frame_fontsize: Some(pt),
                } => pt.get().round() as u32,
                FontOpeningSize::Pixels(px) => px.get(),
                _ => 12,
            };
            let px_i32 = px as i32;
            Ok(Some(ResolvedFontEntityMetrics {
                driver_pixel_size: neovm_eval::emacs_core::eval::DriverPixelSize::opened_strike(px),
                metrics: FontPxProbeResult {
                    pixel_size: px,
                    height: px_i32 + 4,
                    ascent: px_i32,
                    descent: 4,
                    max_width: px_i32,
                    space_width: px_i32 / 2,
                    average_width: px_i32 / 2,
                },
                file: Some(LispString::from_utf8("/fixture/audit.ttf")),
                capability: None,
            }))
        }

        fn clear_font_cache(&mut self) {
            *self.clear_calls.borrow_mut() += 1;
        }
    }

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buf_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let tty_frame = eval
        .frame_manager_mut()
        .create_frame("tty-audit", 80, 24, buf_id);
    let gui_small = eval
        .frame_manager_mut()
        .create_frame("gui-small", 80, 24, buf_id);
    let gui_large = eval
        .frame_manager_mut()
        .create_frame("gui-large", 80, 24, buf_id);
    if let Some(frame) = eval.frame_manager_mut().get_mut(gui_small) {
        frame.window_system = Some(Value::symbol("neo"));
        frame.set_parameter(Value::symbol("fontsize"), Value::fixnum(12));
    }
    if let Some(frame) = eval.frame_manager_mut().get_mut(gui_large) {
        frame.window_system = Some(Value::symbol("neo"));
        frame.set_parameter(Value::symbol("fontsize"), Value::fixnum(24));
    }

    let clear_calls = Rc::new(RefCell::new(0usize));
    let probe_sizes = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(FontInfoAuditHost {
        clear_calls: Rc::clone(&clear_calls),
        probe_sizes: Rc::clone(&probe_sizes),
        matched: Some(ResolvedFontSpecMatch {
            coverage_handle: None,
            driver: None,
            foundry: Some(LispString::from_utf8("fixture")),
            family: LispString::from_utf8("AuditMono"),
            registry: Some(LispString::from_utf8("iso10646-1")),
            file: Some(LispString::from_utf8("/fixture/audit.ttf")),
            weight: Some(FontWeight::NORMAL),
            slant: Some(FontSlant::Normal),
            width: Some(FontWidth::Normal),
            postscript_name: None,
            spacing: Some(100),
            size: None,
        }),
    }));

    // 1. Two GUI frames with different fontsize parameters get distinct metrics.
    let small_info = font_info(
        &mut eval,
        &[Value::string("AuditMono"), Value::make_frame(gui_small.0)],
    )
    .unwrap();
    let large_info = font_info(
        &mut eval,
        &[Value::string("AuditMono"), Value::make_frame(gui_large.0)],
    )
    .unwrap();
    assert_eq!(
        small_info.as_vector_data().unwrap().at(2),
        Value::fixnum(12)
    );
    assert_eq!(
        large_info.as_vector_data().unwrap().at(2),
        Value::fixnum(24)
    );

    // 2. A non-GUI frame is refused even after GUI frames resolved the name:
    // GNU `Ffont_info` decodes FRAME with `decode_window_system_frame`.
    match font_info(
        &mut eval,
        &[Value::string("AuditMono"), Value::make_frame(tty_frame.0)],
    )
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data,
                vec![Value::string("Window system frame should be used")]
            );
        }
        other => panic!("expected the window-system frame error, got {other:?}"),
    }

    // 3. Nonexistent font returns nil, never serving a cached font.
    let missing_info = font_info(
        &mut eval,
        &[Value::string("NoSuchFont"), Value::make_frame(gui_small.0)],
    )
    .unwrap();
    assert!(missing_info.is_nil());

    // 4. Mutating a returned font-info vector does not corrupt subsequent calls.
    small_info.set_vector_slot(0, Value::string("mutated"));
    let fresh_small = font_info(
        &mut eval,
        &[Value::string("AuditMono"), Value::make_frame(gui_small.0)],
    )
    .unwrap();
    assert_ne!(
        fresh_small.as_vector_data().unwrap().at(0),
        Value::string("mutated")
    );

    // 5. `(clear-font-cache)` forwards invalidation to DisplayHost.
    assert!(clear_font_cache(&mut eval, &[]).unwrap().is_nil());
    assert_eq!(*clear_calls.borrow(), 1);
}

#[test]
fn font_family_list_batch_returns_nil() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(font_family_list, vec![]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn font_family_list_rejects_non_nil_frame_designator() {
    crate::test_utils::init_test_tracing();
    let result = call_font_builtin!(font_family_list, vec![Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn eval_font_family_list_accepts_live_frame_designator() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval).0;
    let result = font_family_list(&mut eval, &[Value::make_frame(frame_id)]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn font_family_list_returns_the_selected_frames_platform_families() {
    crate::test_utils::init_test_tracing();
    let requested_frame = Rc::new(RefCell::new(None));
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontFamilyListDisplayHost {
        requested_frame: Rc::clone(&requested_frame),
        families: vec![
            AvailableFontFamilyName::from_utf8("Zed Sans").expect("fixture family"),
            AvailableFontFamilyName::from_utf8("Alpha Mono").expect("fixture family"),
        ],
    }));

    let result =
        font_family_list(&mut eval, &[Value::make_frame(frame_id.0)]).expect("font-family-list");
    let families = neovm_value::value::list_to_vec(&result).expect("proper family list");

    assert_eq!(*requested_frame.borrow(), Some(frame_id));
    assert_eq!(
        families
            .iter()
            .map(|family| family.as_utf8_str().expect("family string"))
            .collect::<Vec<_>>(),
        vec!["Zed Sans", "Alpha Mono"]
    );
}

/// `Ffont_family_list` returns the `symbol-name` of each family symbol
/// (`src/font.c:4460`): the same string object on every call, interned in the
/// obarray, unibyte for ASCII names and multibyte for non-ASCII ones
/// (`make_string`), and raw X server bytes stay unibyte.
#[test]
fn font_family_list_returns_interned_family_symbol_names() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontFamilyListDisplayHost {
        requested_frame: Rc::new(RefCell::new(None)),
        families: vec![
            AvailableFontFamilyName::from_utf8("Zed Sans").expect("fixture family"),
            AvailableFontFamilyName::from_utf8("Caf\u{e9} Mono").expect("fixture family"),
            AvailableFontFamilyName::new(LispString::from_auto_emacs_bytes(
                b"lucida\xe9-".to_vec(),
            ))
            .expect("raw fixture family"),
        ],
    }));

    let frame = Value::make_frame(frame_id.0);
    let first = font_family_list(&mut eval, &[frame]).expect("font-family-list");
    let second = font_family_list(&mut eval, &[frame]).expect("font-family-list");
    let first = neovm_value::value::list_to_vec(&first).expect("family list");
    let second = neovm_value::value::list_to_vec(&second).expect("family list");
    for (a, b) in first.iter().zip(&second) {
        assert!(
            neovm_value::value::eq_value(a, b),
            "each call returns the symbol's own name object"
        );
    }
    let multibyte: Vec<bool> = first
        .iter()
        .map(|name| name.as_lisp_string().expect("string").is_multibyte())
        .collect();
    assert_eq!(multibyte, [false, true, false]);
    assert!(
        eval.obarray().intern_soft("Zed Sans").is_some(),
        "the family symbol is left in the obarray"
    );
}

/// The drivers intern into the current `obarray` (GNU `intern` uses
/// `Vobarray`), so a caller that binds `obarray` gets the family symbols
/// there and the global obarray gains none.
#[test]
fn font_family_list_interns_into_the_bound_obarray() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontFamilyListDisplayHost {
        requested_frame: Rc::new(RefCell::new(None)),
        families: vec![AvailableFontFamilyName::from_utf8("Only Bound Family").expect("family")],
    }));
    let result = eval
        .eval_str(
            r#"(let* ((ob (make-vector 3 0))
                      (names (let ((obarray ob)) (font-family-list))))
                 (list names
                       (and (intern-soft "Only Bound Family" ob) t)
                       (and (intern-soft "Only Bound Family") t)))"#,
        )
        .expect("font-family-list under a bound obarray");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&result),
        r#"(("Only Bound Family") t nil)"#
    );
}

#[test]
fn font_xlfd_name_returns_xlfd() {
    crate::test_utils::init_test_tracing();
    let result = font_xlfd_name(&[Value::make_empty_font_spec()]).unwrap();
    assert_eq!(result.as_utf8_str(), Some("-*-*-*-*-*-*-*-*-*-*-*-*-*-*"));
}

#[test]
fn font_xlfd_name_uses_gnu_spacing_buckets() {
    crate::test_utils::init_test_tracing();

    for (spacing, letter) in [
        (0, "p"),
        (1, "d"),
        (89, "d"),
        (90, "d"),
        (91, "m"),
        (99, "m"),
        (100, "m"),
        (101, "c"),
        (109, "c"),
        (110, "c"),
    ] {
        let spec =
            font_spec(&[Value::keyword("spacing"), Value::fixnum(spacing)]).expect("valid spacing");
        let result = font_xlfd_name(&[spec]).expect("xlfd");
        let expected = format!("-*-*-*-*-*-*-*-*-*-*-{letter}-*-*-*");
        assert_eq!(
            result.as_utf8_str(),
            Some(expected.as_str()),
            "spacing {spacing}"
        );
    }
}

#[test]
fn font_xlfd_name_too_many_args() {
    crate::test_utils::init_test_tracing();
    let result = font_xlfd_name(&[
        Value::make_empty_font_spec(),
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "wrong-number-of-arguments"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn close_font_requires_font_object() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let wrong_nil = close_font(&mut eval, &[Value::NIL]).unwrap_err();
    match wrong_nil.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("font-object"), Value::NIL]);
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }

    let wrong_spec = close_font(&mut eval, &vec![font_spec(&[]).unwrap()]).unwrap_err();
    match wrong_spec.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("font-object"));
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }
}

#[test]
fn close_font_accepts_opaque_font_object_and_checks_arity() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime()); // sets up heap
    let font_obj = build_font_object(&RuntimeFace::new("default"));
    assert!(close_font(&mut eval, &[font_obj]).unwrap().is_nil());
    assert!(
        close_font(&mut eval, &[font_obj, Value::NIL])
            .unwrap()
            .is_nil()
    );

    assert!(close_font(&mut eval, &[]).is_err());
    assert!(close_font(&mut eval, &[Value::NIL, Value::NIL, Value::NIL]).is_err());
}

#[test]
fn font_at_eval_returns_nil_on_terminal_frame_after_position_validation() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);

    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer for terminal font-at test")
        .insert("abc");

    assert!(
        font_at(&mut eval, &[Value::fixnum(1)])
            .expect("valid terminal font-at should evaluate")
            .is_nil()
    );

    let err = font_at(&mut eval, &[Value::fixnum(4)])
        .expect_err("out-of-range terminal font-at should still validate position");
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "args-out-of-range"),
        other => panic!("expected args-out-of-range signal, got {other:?}"),
    }
}

#[test]
fn font_at_eval_reads_source_style_inline_face_keywords() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "JetBrains Mono",
            None,
            Some("JetBrainsMono-Regular"),
            Some(17),
            FontPxProbeResult {
                pixel_size: 14,
                height: 17,
                ascent: 13,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        ..Default::default()
    }));

    let buffer = eval
        .edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer for inline face font-at test");
    buffer.insert("a好b");
    let inline_face = Value::list(vec![
        Value::symbol(":family"),
        Value::string("JetBrains Mono"),
        Value::symbol(":height"),
        Value::make_float(1.2),
        Value::symbol(":weight"),
        Value::symbol("normal"),
    ]);
    let start = buffer_char_pos_to_byte(buffer, 0);
    let end = buffer_char_pos_to_byte(buffer, 3);
    buffer.text_props_put_property_in_emacs_byte_range(
        neovm_edit::buffer::EmacsByteRange::from_usize(start, end),
        Value::symbol("face"),
        inline_face,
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
        Some("JetBrains Mono")
    );
    // After the specbind refactor, font-get :height returns the raw
    // float value from the face spec instead of converting to decipoints.
    let height = font_get(&[font, Value::keyword("height")]).unwrap();
    match height.kind() {
        ValueKind::Float => {
            let v = height.as_float().unwrap();
            assert!((v - 1.2).abs() < 1e-9, "expected 1.2, got {v}");
        }
        other => panic!("expected Float(1.2), got {other:?}"),
    }
}

#[test]
fn font_at_eval_passes_inline_face_weight_and_family_to_display_host() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);

    let captured = Rc::new(RefCell::new(None));
    eval.set_display_host(Box::new(CapturingFontAtDisplayHost {
        last_request: captured.clone(),
    }));

    let buffer = eval
        .edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer for captured font-at test");
    buffer.insert("ab");
    let inline_face = Value::list(vec![
        Value::symbol(":family"),
        Value::string("Noto Sans Mono"),
        Value::symbol(":height"),
        Value::make_float(0.9),
        Value::symbol(":weight"),
        Value::symbol("semi-bold"),
    ]);
    let start = buffer_char_pos_to_byte(buffer, 0);
    let end = buffer_char_pos_to_byte(buffer, 2);
    buffer.text_props_put_property_in_emacs_byte_range(
        neovm_edit::buffer::EmacsByteRange::from_usize(start, end),
        Value::symbol("face"),
        inline_face,
    );

    let unresolved = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();
    assert!(
        unresolved.is_nil(),
        "a missing host realization must not fabricate an opened font"
    );

    let request = captured
        .borrow()
        .clone()
        .expect("display host should capture font-at request");
    assert_eq!(
        request.character,
        neovm_value::emacs_char::EmacsChar::from_char('a')
    );
    assert_eq!(
        request.face.family_runtime_string_owned().as_deref(),
        Some("Noto Sans Mono")
    );
    assert_eq!(request.face.weight, Some(FontWeight::SEMI_BOLD));
    // After the specbind refactor, float heights are treated as relative
    // instead of being converted to absolute decipoints.
    assert_eq!(
        request.face.height,
        Some(crate::face::FaceHeight::Relative(0.9))
    );
}

#[test]
fn font_at_eval_passes_effective_inline_family_to_font_selection() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    assert!(eval.set_face_attribute(
        "default",
        crate::face::LFaceAttr::Family,
        crate::face::FaceAttrValue::Text(Value::string("JetBrainsMono Nerd Font")),
    ));

    let captured = Rc::new(RefCell::new(None));
    eval.set_display_host(Box::new(CapturingFontAtDisplayHost {
        last_request: captured.clone(),
    }));

    let buffer = eval
        .edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer for realized fontset font-at test");
    buffer.insert("\u{f48a}");
    buffer.text_props_put_property_in_emacs_byte_range(
        neovm_edit::buffer::EmacsByteRange::from_usize(0, buffer.total_emacs_byte_len().get()),
        Value::symbol("face"),
        Value::list(vec![
            Value::keyword("family"),
            Value::string("Symbols Nerd Font Mono"),
        ]),
    );

    assert!(
        font_at(&mut eval, &[Value::fixnum(1)])
            .expect("font-at")
            .is_nil(),
        "the capturing host intentionally returns no opened font"
    );

    let request = captured
        .borrow()
        .clone()
        .expect("display host should capture font-at request");
    assert_eq!(
        request.face.family_runtime_string_owned().as_deref(),
        Some("Symbols Nerd Font Mono"),
        "the inline family realizes the ASCII/primary face"
    );
    assert_eq!(request.realized_face_id, None);
    assert_eq!(request.realized_face_epoch, None);
}

#[test]
fn font_at_passes_the_realized_face_redisplay_sealed() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    let captured = Rc::new(RefCell::new(None));
    eval.set_display_host(Box::new(CapturingFontAtDisplayHost {
        last_request: captured.clone(),
    }));
    eval.font_driver = Some(StubFontDriver::realized_fontset(
        |_eval, _frame, _window, _pos| {
            Some(neovm_eval::emacs_core::eval::font_shape::RealizedFaceRef {
                face_id: 7,
                epoch: 3,
                frame_font: false,
            })
        },
    ));
    let buffer = eval
        .edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer");
    buffer.insert("ab");

    assert!(
        font_at(&mut eval, &[Value::fixnum(1)])
            .expect("font-at")
            .is_nil()
    );
    let request = captured.borrow().clone().expect("captured request");
    assert_eq!(request.realized_face_id, Some(7));
    assert_eq!(request.realized_face_epoch, Some(3));

    *captured.borrow_mut() = None;
    assert!(
        font_at(
            &mut eval,
            &[Value::fixnum(0), Value::NIL, Value::string("ab")]
        )
        .expect("string font-at")
        .is_nil()
    );
    let string_request = captured.borrow().clone().expect("string request");
    assert_eq!(
        string_request.realized_face_id, None,
        "a string position has no buffer face id"
    );
    assert_eq!(string_request.realized_face_epoch, None);

    *captured.borrow_mut() = None;
    assert!(
        internal_char_font(&mut eval, &[Value::fixnum(1)])
            .expect("internal-char-font")
            .is_nil()
    );
    let char_font = captured.borrow().clone().expect("char-font request");
    assert_eq!(char_font.realized_face_id, Some(7));
    assert_eq!(char_font.realized_face_epoch, Some(3));

    *captured.borrow_mut() = None;
    assert!(
        internal_char_font(&mut eval, &[Value::NIL, Value::fixnum('a' as i64)])
            .expect("nil-position internal-char-font")
            .is_nil()
    );
    let nil_position = captured.borrow().clone().expect("nil position request");
    assert_eq!(nil_position.realized_face_id, None);
    assert_eq!(nil_position.realized_face_epoch, None);
}

#[test]
fn font_at_eval_prefers_backend_selected_font_match_when_available() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Noto Sans Mono CJK SC",
            Some("/tmp/NotoSansMonoCJKsc-Regular.otf"),
            Some("NotoSansMonoCJKsc-Regular"),
            Some(0x2A),
            FontPxProbeResult {
                pixel_size: 15,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        ..Default::default()
    }));

    let buffer = eval
        .edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer for backend font-at test");
    buffer.insert("a好b");
    let inline_face = Value::list(vec![
        Value::symbol(":family"),
        Value::string("JetBrains Mono"),
        Value::symbol(":weight"),
        Value::symbol("normal"),
    ]);
    let start = buffer_char_pos_to_byte(buffer, 1);
    let end = buffer_char_pos_to_byte(buffer, 2);
    buffer.text_props_put_property_in_emacs_byte_range(
        neovm_edit::buffer::EmacsByteRange::from_usize(start, end),
        Value::symbol("face"),
        inline_face,
    );

    let font = font_at(&mut eval, &[Value::fixnum(2)]).unwrap();
    assert_eq!(
        font_get(&[font, Value::keyword("family")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("Noto Sans Mono CJK SC")
    );
    // FONT_FILE_INDEX is an object-only slot in GNU (src/font.h), so
    // `font-get' on a font-object does not return it; font-info does.
    assert!(font_get(&[font, Value::keyword("file")]).unwrap().is_nil());
    let info = font_info(&mut eval, &[font]).unwrap();
    let values = info.as_vector_data().expect("font info vector");
    assert_eq!(
        values.at(12).as_utf8_str(),
        Some("/tmp/NotoSansMonoCJKsc-Regular.otf")
    );
}

#[test]
fn internal_char_font_returns_font_object_and_glyph_code() {
    // GNU `internal-char-font` returns (FONT-OBJECT . GLYPH-CODE); `describe-char`
    // uses it for the "display: by this font (glyph code)" line. The glyph code
    // is the font-driver glyph index the host reports for the character.
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Noto Sans Mono CJK SC",
            Some("/tmp/NotoSansMonoCJKsc-Regular.otf"),
            Some("NotoSansMonoCJKsc-Regular"),
            Some(0x2A),
            FontPxProbeResult {
                pixel_size: 15,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        ..Default::default()
    }));
    let buffer = eval
        .edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer for internal-char-font test");
    buffer.insert("a好b");

    let result = internal_char_font(&mut eval, &[Value::fixnum(2)]).unwrap();
    assert_eq!(
        font_get(&[result.cons_car(), Value::keyword("family")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("Noto Sans Mono CJK SC")
    );
    assert_eq!(result.cons_cdr(), Value::fixnum(0x2A));
}

#[test]
fn internal_char_font_uses_explicit_character_at_a_buffer_position() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Noto Sans Mono CJK SC",
            None,
            Some("NotoSansMonoCJKsc-Regular"),
            Some(0x2A),
            FontPxProbeResult {
                pixel_size: 15,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        ..Default::default()
    }));
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("abc");

    let result = internal_char_font(
        &mut eval,
        &[Value::fixnum(1), Value::fixnum(i64::from('好' as u32))],
    )
    .unwrap();
    assert!(result.cons_car().is_font_object());
    assert_eq!(result.cons_cdr(), Value::fixnum(0x2A));
}

#[test]
fn char_font_resolution_publishes_the_live_symbol_font_policy_to_the_host() {
    // GNU `face_for_char` decides primary-font reuse for symbols from the
    // live `use-default-font-for-symbols` and `char-script-table` on every
    // character lookup (src/fontset.c:930-948 at
    // a360712c9d272d950d8d8255ef74570f7e90b7d9), keeping the ASCII face's
    // font and opening nothing. The display host owns a separate
    // font-selection state with no other policy source, so the evaluator
    // must publish both inputs where GNU reads them. Without this sync a
    // covered symbol falls through to fontset fallback, which materializes
    // another font and changes the connection's smallest-opened-font height.
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    let published: Rc<RefCell<Vec<(bool, Option<Value>)>>> = Rc::default();
    eval.set_display_host(Box::new(SymbolPolicyCapturingHost {
        published: Rc::clone(&published),
    }));

    internal_char_font(&mut eval, &[Value::NIL, Value::fixnum(0x2018)]).unwrap();
    let live_table = neovm_eval::emacs_core::builtins::symbols::builtin_symbol_value_1(
        &mut eval,
        Value::symbol(neovm_value::intern::WellKnown::CharScriptTable),
    )
    .expect("char-script-table is registered");
    assert_eq!(
        published.borrow().as_slice(),
        &[(true, Some(live_table))],
        "the DEFVAR_BOOL default must publish symbol reuse with the live table"
    );

    eval.eval_str("(setq use-default-font-for-symbols nil)")
        .expect("disable the symbol reuse policy");
    internal_char_font(&mut eval, &[Value::NIL, Value::fixnum(0x2018)]).unwrap();
    assert_eq!(
        published.borrow().last(),
        Some(&(false, Some(live_table))),
        "a live setq must reach the host on the next character lookup"
    );
}

#[test]
fn internal_char_font_returns_nil_when_current_buffer_is_not_displayed() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Noto Sans Mono CJK SC",
            None,
            Some("NotoSansMonoCJKsc-Regular"),
            Some(0x2A),
            FontPxProbeResult {
                pixel_size: 15,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        ..Default::default()
    }));
    let hidden = eval
        .edit
        .buffers
        .create_buffer(" *internal-char-font-hidden*");
    eval.edit.buffers.set_current(hidden);
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("hidden current buffer")
        .insert("好");

    let result = internal_char_font(&mut eval, &[Value::fixnum(1)]).unwrap();
    assert!(result.is_nil());

    let err = internal_char_font(
        &mut eval,
        &[Value::fixnum(1), Value::symbol("not-a-character")],
    )
    .unwrap_err();
    assert!(if matches!(
        err.kind(),
        FlowRef::Signal(sig)
            if sig.symbol_name() == "wrong-type-argument"
                && sig.data == vec![Value::symbol("wholenump"), Value::symbol("not-a-character")]
    ) {
        drop(err);
        true
    } else {
        false
    });
}

#[test]
fn internal_char_font_returns_nil_when_the_driver_cannot_encode_the_character() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Noto Sans Mono CJK SC",
            None,
            Some("NotoSansMonoCJKsc-Regular"),
            None,
            FontPxProbeResult {
                pixel_size: 15,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        ..Default::default()
    }));

    let result = internal_char_font(
        &mut eval,
        &[Value::NIL, Value::fixnum(i64::from('好' as u32))],
    )
    .unwrap();
    assert!(result.is_nil());
}

#[test]
fn internal_char_font_preserves_the_full_emacs_character_domain_to_the_host() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    let captured = Rc::new(RefCell::new(None));
    eval.set_display_host(Box::new(CapturingFontAtDisplayHost {
        last_request: captured.clone(),
    }));

    let codes = [
        0x11_0000,
        neovm_value::emacs_char::EmacsChar::from_byte8(0x80).code(),
    ];
    for code in codes {
        let result =
            internal_char_font(&mut eval, &[Value::NIL, Value::fixnum(i64::from(code))]).unwrap();
        assert!(result.is_nil());
        assert_eq!(
            captured
                .borrow()
                .as_ref()
                .expect("font host request")
                .character,
            neovm_value::emacs_char::EmacsChar::from_code(code).unwrap(),
        );
    }
}

#[test]
fn internal_char_font_nil_position_does_not_rebuild_the_face_table_per_call() {
    // `(internal-char-font nil CH)` is the `char-displayable-p` path magit
    // hits once per section ellipsis. GNU realizes the default face from the
    // frame cache and rebuilds only after a face change. Walking every Lisp
    // face on each call is the #829 gap.
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    reset_frame_lisp_face_table_rebuilds();
    const CALLS: u64 = 8;
    for _ in 0..CALLS {
        internal_char_font(&mut eval, &[Value::NIL, Value::fixnum(0x2026)]).unwrap();
    }
    let rebuilds = frame_lisp_face_table_rebuilds();
    assert!(
        rebuilds <= 1,
        "{CALLS} nil-position internal-char-font calls rebuilt the face table {rebuilds} times"
    );
}

#[test]
fn composition_font_or_frame_at_returns_tty_frame_and_honors_tty_type_inhibition() {
    crate::test_utils::init_test_tracing();
    struct TerminalRuntimeResetGuard;
    impl Drop for TerminalRuntimeResetGuard {
        fn drop(&mut self) {
            crate::emacs_core::terminal::pure::reset_terminal_thread_locals();
            crate::emacs_core::terminal::pure::reset_terminal_runtime();
        }
    }
    let _reset_guard = TerminalRuntimeResetGuard;
    crate::emacs_core::terminal::pure::reset_terminal_thread_locals();
    crate::emacs_core::terminal::pure::configure_terminal_runtime(
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::interactive(
            Some("xterm-256color".to_string()),
            neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities::full_with_color_cells(256),
        ),
    );

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buf_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("cafe\u{0301}\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("tty-comp", 80, 24, buf_id);
    eval.obarray_mut()
        .set_symbol_value("auto-composition-mode", Value::T);

    let tty_type =
        crate::emacs_core::terminal::pure::builtin_tty_type(&mut eval, &[]).expect("tty-type");
    assert_eq!(
        tty_type,
        Value::string("xterm-256color"),
        "interactive TTY terminal must report a concrete tty-type string"
    );

    let result = composition_font_or_frame_at(&mut eval, 4, Value::NIL);
    assert_eq!(
        result,
        Some(Value::make_frame(frame_id.0)),
        "non-window frame must return win->frame per GNU autocmp_chars"
    );

    // Non-matching string auto-composition-mode does not inhibit.
    eval.obarray_mut()
        .set_symbol_value("auto-composition-mode", Value::string("vt100"));
    assert_eq!(
        composition_font_or_frame_at(&mut eval, 4, Value::NIL),
        Some(Value::make_frame(frame_id.0)),
    );

    // Matching tty-type string inhibits (GNU inhibit_auto_composition).
    eval.obarray_mut()
        .set_symbol_value("auto-composition-mode", tty_type);
    assert_eq!(
        composition_font_or_frame_at(&mut eval, 4, Value::NIL),
        None,
        "matching tty-type string must inhibit automatic composition"
    );

    eval.obarray_mut()
        .set_symbol_value("auto-composition-mode", Value::NIL);
    assert_eq!(composition_font_or_frame_at(&mut eval, 4, Value::NIL), None);
}

#[test]
fn composition_font_or_frame_at_gui_uses_cached_realized_face_table() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("cafe\u{0301}\n");
    eval.obarray_mut()
        .set_symbol_value("auto-composition-mode", Value::T);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "DejaVu Sans Mono",
            None,
            Some("DejaVuSansMono"),
            Some(0x45),
            FontPxProbeResult {
                pixel_size: 14,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 8,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        match_char: Some(u32::from('e')),
        ..Default::default()
    }));

    reset_frame_lisp_face_table_rebuilds();
    const CALLS: u64 = 16;
    let mut first = None;
    for _ in 0..CALLS {
        let font = composition_font_or_frame_at(&mut eval, 4, Value::NIL)
            .expect("GUI frame must resolve a font object");
        assert!(font.is_font_object(), "GUI result must be a font object");
        if let Some(prev) = first {
            assert_eq!(font, prev, "realized face font object must be reused");
        } else {
            first = Some(font);
        }
    }
    let string = Value::string("cafe\u{0301}");
    let string_font = composition_font_or_frame_at(&mut eval, 3, string)
        .expect("GUI frame must resolve a font object for string position");
    assert_eq!(
        Some(string_font),
        first,
        "GUI string position must reuse the realized font object"
    );
    let rebuilds = frame_lisp_face_table_rebuilds();
    assert!(
        rebuilds <= 1,
        "{CALLS} composition_font_or_frame_at calls rebuilt the face table {rebuilds} times"
    );
}

#[test]
fn internal_char_font_uses_the_default_face_after_a_face_attribute_change() {
    // GNU `Finternal_char_font` reads the realized default face, so a
    // `set-face-attribute` on `default` changes the font object on the next
    // nil-position call (`:height 240` moves the opened size; the glyph code
    // stays). The full table walk must still not run once per call.
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Noto Sans Mono CJK SC",
            None,
            Some("NotoSansMonoCJKsc-Regular"),
            Some(0x2A),
            FontPxProbeResult {
                pixel_size: 15,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        ..Default::default()
    }));
    let ch = Value::fixnum(i64::from('好' as u32));
    reset_frame_lisp_face_table_rebuilds();
    let before = internal_char_font(&mut eval, &[Value::NIL, ch]).unwrap();
    let before_height = font_get(&[before.cons_car(), Value::keyword(":height")]).unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword(":height"),
            Value::fixnum(240),
        ],
    )
    .unwrap();
    let after = internal_char_font(&mut eval, &[Value::NIL, ch]).unwrap();
    let after_height = font_get(&[after.cons_car(), Value::keyword(":height")]).unwrap();
    assert_ne!(before_height, after_height);
    assert_eq!(after_height, Value::fixnum(240));
    assert_eq!(before.cons_cdr(), Value::fixnum(0x2A));
    assert_eq!(after.cons_cdr(), Value::fixnum(0x2A));
    for _ in 0..7 {
        internal_char_font(&mut eval, &[Value::NIL, ch]).unwrap();
    }
    let rebuilds = frame_lisp_face_table_rebuilds();
    assert!(
        rebuilds <= 1,
        "face-attribute change must not restore a per-call rebuild ({rebuilds})"
    );
}

#[test]
fn internal_char_font_reuses_one_font_object_for_a_realized_face() {
    // GNU `Finternal_char_font` returns the realized face's font
    // (`XSETFONT` of `face->font`, src/font.c:4815-4824). Repeated
    // nil-position calls for one character are `eq` while the face is
    // unchanged, and the OTF capability list is built once for that font.
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    let glyph = 0x24B;
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Noto Sans Mono CJK SC",
            Some("NotoSansMonoCJKsc-Regular.otf"),
            Some("NotoSansMonoCJKsc-Regular"),
            Some(glyph),
            FontPxProbeResult {
                pixel_size: 15,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            Some(FontOtfCapability {
                gsub: vec![("DFLT".into(), vec![(None, vec!["liga".into()])])],
                gpos: Vec::new(),
            }),
        )),
        match_char: Some(0x2026),
        ..Default::default()
    }));
    reset_opened_font_otf_builds();
    const CALLS: u64 = 8;
    let mut fonts = Vec::with_capacity(CALLS as usize);
    for _ in 0..CALLS {
        let result = internal_char_font(&mut eval, &[Value::NIL, Value::fixnum(0x2026)]).unwrap();
        assert_eq!(result.cons_cdr(), Value::fixnum(i64::from(glyph)));
        fonts.push(result.cons_car());
    }
    let builds = opened_font_otf_builds();
    assert!(
        builds <= 1,
        "{CALLS} nil-position internal-char-font calls built the OTF capability list {builds} times"
    );
    for font in fonts.iter().skip(1) {
        assert!(
            neovm_value::value::eq_value(&fonts[0], font),
            "realized font object must stay eq across nil-position calls"
        );
    }
}

// -----------------------------------------------------------------------
// Face builtins
// -----------------------------------------------------------------------

#[test]
fn font_info_eval_accepts_font_object_on_live_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.window_system = Some(Value::symbol("neo"));
        frame.font_pixel_size = 18.0;
        frame.char_width = 9.0;
        frame.char_height = 18.0;
    }
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Test Mono",
            None,
            Some("TestMono-Regular"),
            Some(11),
            FontPxProbeResult {
                pixel_size: 18,
                height: 18,
                ascent: 14,
                descent: 4,
                max_width: 9,
                space_width: 9,
                average_width: 9,
            },
            None,
        )),
        ..Default::default()
    }));
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("好");

    let font = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();
    let info = font_info(&mut eval, &[font]).unwrap();
    if !info.is_vector() {
        panic!("expected font info vector");
    };
    let values = info.as_vector_data().unwrap().clone();
    assert_eq!(values.len(), 14);
    assert_eq!(
        values[1].as_utf8_str(),
        Some("Test Mono:pixelsize=18:weight=regular:slant=normal:width=normal:scalable=true")
    );
    assert_eq!(values[3].as_int(), Some(18));
    // GNU ftfont_open initializes these composition controls independently
    // of the font's ascent. font-at objects must report them like entities.
    assert_eq!(
        values[4..7]
            .iter()
            .map(|value| value.as_int())
            .collect::<Vec<_>>(),
        vec![Some(0); 3]
    );
    assert_eq!(values[8].as_int(), Some(14));
    assert_eq!(values[10].as_int(), Some(9));
    assert_eq!(values[11].as_int(), Some(9));
}

#[test]
fn query_font_uses_stored_metrics_when_file_probe_is_unavailable() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.window_system = Some(Value::symbol("neo"));
        frame.font_pixel_size = 18.0;
        frame.char_width = 9.0;
        frame.char_height = 18.0;
    }
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Noto Sans Mono CJK SC",
            Some("/tmp/NotoSansMonoCJKsc-Regular.otf"),
            Some("NotoSansMonoCJKsc-Regular"),
            Some(0x2A),
            FontPxProbeResult {
                pixel_size: 17,
                height: 18,
                ascent: 13,
                descent: 5,
                max_width: 19,
                space_width: 11,
                average_width: 12,
            },
            Some(FontOtfCapability {
                gsub: vec![("latn".to_owned(), vec![(None, vec!["liga".to_owned()])])],
                gpos: Vec::new(),
            }),
        )),
        // The file exists in the object identity, but a later host probe is
        // unavailable. `query-font` must read the opened object, not retry it.
        metrics: None,
        capability: None,
        match_char: None,
    }));
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("a好b");

    let font = font_at(&mut eval, &[Value::fixnum(2)]).unwrap();
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .window_system = None;
    let query = query_font(&mut eval, &[font]).unwrap();
    let values = query.as_vector_data().expect("query-font vector");

    assert_eq!(values.len(), 9);
    assert!(
        values
            .at(0)
            .as_utf8_str()
            .is_some_and(|name| name.contains("-17-"))
    );
    assert_eq!(
        values.at(1).as_utf8_str(),
        Some("/tmp/NotoSansMonoCJKsc-Regular.otf")
    );
    for (index, expected) in [(2, 17), (3, 19), (4, 13), (5, 5), (6, 11), (7, 12)] {
        assert_eq!(values.at(index).as_int(), Some(expected), "slot {index}");
    }
    assert_eq!(
        values.at(8).cons_car().as_bare_symbol_name(),
        Some("opentype")
    );
    assert!(values.at(8).cons_cdr().cons_car().is_cons());

    let err = query_font(&mut eval, &[Value::NIL]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.data, vec![Value::symbol("font-object"), Value::NIL])
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }

    let fabricated = Value::vector(vec![Value::keyword(FONT_OBJECT_TAG)]);
    let err = query_font(&mut eval, &[fabricated]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.data, vec![Value::symbol("font-object"), fabricated])
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }
}

#[test]
fn query_font_uses_opened_object_metrics_without_a_font_file() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.font_pixel_size = 31.0;
        frame.char_width = 16.0;
        frame.char_height = 34.0;
    }
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "Memory Sans",
            None,
            Some("MemorySans-Regular"),
            Some(7),
            FontPxProbeResult {
                pixel_size: 17,
                height: 21,
                ascent: 15,
                descent: 6,
                max_width: 19,
                space_width: 8,
                average_width: 10,
            },
            None,
        )),
        metrics: Some(FontPxProbeResult {
            pixel_size: 17,
            height: 21,
            ascent: 15,
            descent: 6,
            max_width: 19,
            space_width: 8,
            average_width: 10,
        }),
        capability: None,
        match_char: None,
    }));
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("好");

    let font = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();
    let query = query_font(&mut eval, &[font]).unwrap();
    let values = query.as_vector_data().expect("query-font vector");

    assert!(values.at(1).is_nil(), "a memory font may have no filename");
    for (index, expected) in [(2, 17), (3, 19), (4, 15), (5, 6), (6, 8), (7, 10)] {
        assert_eq!(values.at(index).as_int(), Some(expected), "slot {index}");
    }
}

#[test]
fn opened_font_retains_exact_backend_identity_and_variations() {
    use neomacs_display_protocol::font::{
        FontFileAsset, FontOutlineAsset, FontReplay, FontSlantKind, FontVariationCoord,
        ResolvedFont, ResolvedFontId, ResolvedFontIdentity,
    };

    crate::test_utils::init_test_tracing();
    let identity = ResolvedFontIdentity::from_file_with_variations(
        "./tmp/VariableSans.ttc",
        3,
        Some("VariableSans-Semibold".to_string()),
        vec![FontVariationCoord::try_new(u32::from_be_bytes(*b"wght"), 620.0).unwrap()],
    );
    let metrics = FontPxProbeResult {
        pixel_size: 19,
        height: 24,
        ascent: 18,
        descent: 6,
        max_width: 14,
        space_width: 9,
        average_width: 11,
    };
    let matched = ResolvedFontMatch {
        font: neovm_eval::emacs_core::eval::ResolvedOpenedFont {
            resolved: ResolvedFont {
                id: ResolvedFontId(41),
                identity: identity.clone(),
                replay: FontReplay::Swash {
                    asset: FontOutlineAsset::File(
                        FontFileAsset::new("./tmp/VariableSans.ttc", 3).expect("fixture path"),
                    ),
                },
                family: "Variable Sans".to_string(),
                full_name: Some("Variable Sans Semibold".to_string()),
                postscript_name: Some("VariableSans-Semibold".to_string()),
                weight: 620,
                slant: FontSlantKind::Normal,
                width: 5,
                pixel_size: 19.0,
                ascent_px: 18.0,
                descent_px: 6.0,
                space_advance_px: 9.0,
                glyph_advance: Default::default(),
                spacing: None,
                raster_policy: neomacs_display_protocol::FaceRasterPolicy::Unmatched,
            },
            foundry: Some(LispString::from_utf8("TEST")),
            slant: FontSlant::Normal,
            metrics,
            capability: None,
        },
        glyph_code: Some(17),
    };

    let object = opened_font_from_resolved_match(&RuntimeFace::new("default"), &matched);
    assert_eq!(
        object.as_font_data().expect("native font payload").identity,
        identity
    );
    // GNU's Ffont_get (src/font.c) reads only the font property indices and
    // FONT_EXTRA_INDEX; the object-only FONT_FULLNAME_INDEX slot (src/font.h)
    // is exposed through `font-info', not `font-get'.
    assert!(
        font_get(&[object, Value::keyword("full-name")])
            .unwrap()
            .is_nil()
    );
    let info = OpenedFont::decode(&object)
        .expect("opened font payload")
        .info_vector();
    let values = info.as_vector_data().expect("font info vector");
    assert_eq!(values.at(1).as_utf8_str(), Some("Variable Sans Semibold"));
    assert_eq!(
        font_get(&[object, Value::keyword("postscript-name")])
            .unwrap()
            .as_utf8_str(),
        Some("VariableSans-Semibold")
    );
}

#[test]
fn font_info_eval_reports_font_vector_file_slot_on_live_gui_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.window_system = Some(Value::symbol("neo"));
        frame.font_pixel_size = 18.0;
        frame.char_width = 9.0;
        frame.char_height = 18.0;
    }

    let mut face = RuntimeFace::new("default");
    face.family = Some(Value::symbol("Noto Sans"));
    let font = finish_opened_font(
        font_object_property_fields(&face, Some(18)),
        Some(&LispString::from_utf8("/tmp/NotoSans.ttf")),
        None,
        OpenedFontMetrics::fallback(18),
        None,
        neomacs_display_protocol::font::ResolvedFontIdentity::from_file(
            "/tmp/NotoSans.ttf",
            0,
            None,
        ),
    );
    let info = font_info(&mut eval, &[font]).unwrap();
    let values = info.as_vector_data().expect("font info vector");

    assert_eq!(values.len(), 14);
    assert_eq!(values.at(12).as_utf8_str(), Some("/tmp/NotoSans.ttf"));
}

#[test]
fn font_shape_gstring_rejects_invalid_shape_and_accepts_valid_opened_font() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let invalid = Value::vector(vec![Value::fixnum(0)]);
    let err = font_shape_gstring(&mut eval, &[invalid, Value::NIL]).unwrap_err();
    assert!(
        if matches!(err.kind(), FlowRef::Signal(sig) if sig.symbol_name() == "error") {
            drop(err);
            true
        } else {
            false
        }
    );

    let font = build_font_object(&RuntimeFace::new("default"));
    let gstring = neovm_text::emacs_core::composite::composition_get_gstring(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(2),
            font,
            Value::string("ab"),
        ],
    )
    .expect("composition-get-gstring should build a GNU-shaped gstring");
    assert!(neovm_text::emacs_core::composite::composition_gstring_p(
        &eval, gstring
    ));
    assert!(
        font_shape_gstring(&mut eval, &[gstring, Value::NIL])
            .expect("valid uncached glyph string")
            .is_nil()
    );
}

#[test]
fn font_shape_gstring_fills_slots_through_the_installed_shaper() {
    // Issue #447: the ligature flow is auto-compose-chars -> rule function
    // (e.g. font-shape-gstring) -> shaped gstring whose slots carry the
    // font's shaped glyphs. GNU's Ffont_shape_gstring runs the font driver's
    // shape method, truncates the glyph vector at the produced count,
    // validates the cluster coverage (first from == 0; monotone from/to with
    // same-cluster sharing), and returns the gstring — nil only when the
    // driver cannot shape. The stub returned nil unconditionally, which made
    // every font-shaped ligature composition fail.
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());

    let font = build_font_object(&RuntimeFace::new("default"));
    let gstring = neovm_text::emacs_core::composite::composition_get_gstring(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(2),
            font,
            Value::string("fi"),
        ],
    )
    .expect("composition-get-gstring should build a GNU-shaped gstring");

    // A test shaper shaped as ONE ligature glyph covering both characters:
    // slot[2] = [from=0 to=1 code=0xF1 width=13 …], slot[3] = nil.
    eval.font_driver = Some(StubFontDriver::shape(|_eval, gstring, _direction| {
        let Some(slots) = gstring.as_vector_data() else {
            return crate::emacs_core::font::GstringShapeOutcome::NotShapable;
        };
        if slots.len() < 4 {
            return crate::emacs_core::font::GstringShapeOutcome::NeedLargerGlyphs;
        }
        gstring.set_vector_slot(
            2,
            Value::vector(vec![
                Value::fixnum(0),
                Value::fixnum(1),
                Value::NIL,
                Value::fixnum(0xF1),
                Value::fixnum(13),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
        );
        gstring.set_vector_slot(3, Value::NIL);
        crate::emacs_core::font::GstringShapeOutcome::Shaped(1)
    }));

    let shaped = font_shape_gstring(&mut eval, &[gstring.clone(), Value::NIL])
        .expect("shaping should not signal");
    // GNU `Ffont_shape_gstring` ends in `composition_gstring_put_cache`
    // (src/font.c:4685), which stores and returns a COPY of the header and
    // shaped glyphs with its ID slot set (src/composite.c:663-669).  The
    // input object keeps its nil ID, so it is not the returned gstring.
    assert_ne!(shaped.bits(), gstring.bits(), "GNU returns the cached copy");
    let slots = shaped.as_vector_data().expect("gstring vector");
    assert!(
        slots.at(1).as_int().is_some(),
        "the cached copy carries its shape id"
    );
    assert_eq!(slots.len(), 3, "the copy holds exactly the shaped glyphs");
    let glyph_val = slots.at(2);
    let glyph = glyph_val.as_vector_data().expect("first glyph slot");
    assert_eq!(glyph.at(0), Value::fixnum(0), "from");
    assert_eq!(glyph.at(1), Value::fixnum(1), "to");
    assert_eq!(glyph.at(3), Value::fixnum(0xF1), "the shaper's glyph code");
    assert_eq!(glyph.at(4), Value::fixnum(13), "the shaper's advance");
}

#[test]
fn font_shape_gstring_accepts_several_glyphs_in_one_cluster() {
    // GNU's coverage rule (src/font.c Ffont_shape_gstring) compares a glyph's
    // FROM with the PREVIOUS GLYPH's FROM: glyphs of one grapheme cluster all
    // share a single from/to pair, and that `to` may span more than one
    // character.  Comparing against the previous TO instead rejected a
    // shaped base+mark cluster such as Devanagari "ते" (two glyphs, from=0
    // to=1), so find-composition returned nil for a composition the display
    // matrix had drawn (issue #785).
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());

    let font = build_font_object(&RuntimeFace::new("default"));
    let gstring = neovm_text::emacs_core::composite::composition_get_gstring(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(3),
            font,
            Value::string("abc"),
        ],
    )
    .expect("composition-get-gstring should build a GNU-shaped gstring");

    // "ab" is one cluster with two glyphs (from=0 to=1); "c" is its own
    // cluster (from=2 to=2).
    eval.font_driver = Some(StubFontDriver::shape(|_eval, gstring, _direction| {
        let Some(slots) = gstring.as_vector_data() else {
            return crate::emacs_core::font::GstringShapeOutcome::NotShapable;
        };
        if slots.len() < 5 {
            return crate::emacs_core::font::GstringShapeOutcome::NeedLargerGlyphs;
        }
        let glyph = |from: i64, to: i64, code: i64, width: i64| {
            Value::vector(vec![
                Value::fixnum(from),
                Value::fixnum(to),
                Value::NIL,
                Value::fixnum(code),
                Value::fixnum(width),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ])
        };
        gstring.set_vector_slot(2, glyph(0, 1, 0xE1, 7));
        gstring.set_vector_slot(3, glyph(0, 1, 0xE2, 0));
        gstring.set_vector_slot(4, glyph(2, 2, 0xE3, 9));
        gstring.set_vector_slot(5, Value::NIL);
        crate::emacs_core::font::GstringShapeOutcome::Shaped(3)
    }));

    let shaped = font_shape_gstring(&mut eval, &[gstring.clone(), Value::NIL])
        .expect("a shared-cluster gstring must not signal");
    assert!(
        !shaped.is_nil(),
        "a multi-glyph cluster whose to spans its characters must shape"
    );
    let slots = shaped.as_vector_data().expect("gstring vector");
    let first_val = slots.at(2);
    let first = first_val.as_vector_data().expect("first glyph");
    let second_val = slots.at(3);
    let second = second_val.as_vector_data().expect("second glyph");
    let third_val = slots.at(4);
    let third = third_val.as_vector_data().expect("third glyph");
    assert_eq!(
        (first.at(0).as_int(), first.at(1).as_int()),
        (Some(0), Some(1))
    );
    assert_eq!(
        (second.at(0).as_int(), second.at(1).as_int()),
        (Some(0), Some(1)),
        "same cluster keeps the same from/to"
    );
    assert_eq!(
        (third.at(0).as_int(), third.at(1).as_int()),
        (Some(2), Some(2))
    );
}

#[test]
fn font_shape_gstring_adjusts_zero_width_clusters() {
    // GNU composition_gstring_adjust_zero_width (composite.c:798): a cluster
    // whose glyphs accumulate zero width gets its last glyph's ADJUSTMENT
    // set to [0 0 width+1] so the cursor can be placed on it.
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let font = build_font_object(&RuntimeFace::new("default"));
    let gstring = neovm_text::emacs_core::composite::composition_get_gstring(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(2),
            font,
            Value::string("fi"),
        ],
    )
    .expect("gstring");

    // A shaper that produces two ZERO-ADVANCE glyphs (e.g. combining marks).
    eval.font_driver = Some(StubFontDriver::shape(|_eval, gstring, _direction| {
        gstring.set_vector_slot(
            2,
            Value::vector(vec![
                Value::fixnum(0),
                Value::fixnum(0),
                Value::NIL,
                Value::fixnum(0x111),
                Value::fixnum(0),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
        );
        gstring.set_vector_slot(
            3,
            Value::vector(vec![
                Value::fixnum(1),
                Value::fixnum(1),
                Value::NIL,
                Value::fixnum(0x112),
                Value::fixnum(0),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
        );
        crate::emacs_core::font::GstringShapeOutcome::Shaped(2)
    }));

    let shaped = font_shape_gstring(&mut eval, &[gstring, Value::NIL])
        .expect("zero-width shaping should succeed");
    let slots = shaped.as_vector_data().expect("gstring vector");
    for index in [2usize, 3usize] {
        let glyph_val = slots.at(index);
        let glyph = glyph_val.as_vector_data().expect("glyph slot");
        // GNU's LGLYPH layout (lisp/composite.el `lglyph-adjustment`) is
        // index 9; slots 5..8 are lbearing/rbearing/ascent/descent.
        assert!(
            glyph.at(5).is_nil(),
            "slot 5 is LBEARING, not the adjustment"
        );
        let adj_val = glyph.at(9);
        let adjustment = adj_val
            .as_vector_data()
            .expect("zero-width cluster must get its last glyph's ADJUSTMENT set to [0 0 width+1]");
        assert_eq!(adjustment.at(0), Value::fixnum(0));
        assert_eq!(adjustment.at(1), Value::fixnum(0));
        assert_eq!(adjustment.at(2), Value::fixnum(1), "width + 1");
    }
}

#[test]
fn font_shape_gstring_caches_by_header_and_returns_the_cached_gstring() {
    // GNU caches shaped gstrings by header (composition_gstring_put_cache):
    // a second font-shape-gstring call with the same header returns the
    // CACHED gstring (with its ID slot set), not a fresh shaping.
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let _font = build_font_object(&RuntimeFace::new("default"));
    let build = |eval: &mut Context| {
        neovm_text::emacs_core::composite::composition_get_gstring(
            eval,
            &[
                Value::fixnum(0),
                Value::fixnum(2),
                build_font_object(&RuntimeFace::new("default")),
                Value::string("fi"),
            ],
        )
        .expect("gstring")
    };

    eval.font_driver = Some(StubFontDriver::shape(|_eval, gstring, _direction| {
        gstring.set_vector_slot(
            2,
            Value::vector(vec![
                Value::fixnum(0),
                Value::fixnum(1),
                Value::NIL,
                Value::fixnum(0xF1),
                Value::fixnum(13),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
        );
        gstring.set_vector_slot(3, Value::NIL);
        crate::emacs_core::font::GstringShapeOutcome::Shaped(1)
    }));

    let fresh = build(&mut eval);
    let first = font_shape_gstring(&mut eval, &[fresh, Value::NIL]).expect("first shaping");
    let fresh = build(&mut eval);
    let second =
        font_shape_gstring(&mut eval, &[fresh, Value::NIL]).expect("second shaping (cache hit)");

    assert!(
        second == first,
        "the cache hit must return the cached gstring"
    );
    assert!(
        second.as_vector_data().expect("g").at(1).as_int().is_some(),
        "the cached gstring carries its shape id"
    );
    // The driver ran exactly once: shape both calls and count the driver
    // invocations through the id monotonicity — the second call's ID equals
    // the first's (same cache entry), proving no re-shape.
}

#[test]
fn font_shape_gstring_cache_key_separates_same_family_and_pixel_weight() {
    // GNU keys the shaped-gstring cache on the whole header
    // `[FONT-OBJECT C1 ...]` under `equal`
    // (`composition_gstring_put_cache`, src/composite.c).  Two font objects
    // with the same family and pixel size but different weights must not
    // share an entry: a cached bold width would otherwise be reused for the
    // regular face (and vice versa).
    crate::test_utils::init_test_tracing();
    use neovm_text::emacs_core::text_host::TextHost;
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let regular = build_font_object(&RuntimeFace::new("default"));
    let mut bold_face = RuntimeFace::new("default");
    bold_face.weight = Some(neovm_value::display_vocab::FontWeight::Bold);
    let bold = build_font_object(&bold_face);

    let mut next_width = 7i64;
    eval.font_driver = Some(StubFontDriver::shape(move |_eval, gstring, _direction| {
        let width = next_width;
        next_width += 2;
        gstring.set_vector_slot(
            2,
            Value::vector(vec![
                Value::fixnum(0),
                Value::fixnum(1),
                Value::fixnum(0x66),
                Value::fixnum(0x66),
                Value::fixnum(width),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
        );
        gstring.set_vector_slot(3, Value::NIL);
        crate::emacs_core::font::GstringShapeOutcome::Shaped(1)
    }));
    let build = |eval: &mut Context, font: Value| {
        neovm_text::emacs_core::composite::composition_get_gstring(
            eval,
            &[
                Value::fixnum(0),
                Value::fixnum(2),
                font,
                Value::string("fi"),
            ],
        )
        .expect("gstring")
    };

    let input = build(&mut eval, regular);
    let regular_gstring =
        font_shape_gstring(&mut eval, &[input, Value::NIL]).expect("regular shaping");
    let input = build(&mut eval, bold);
    let bold_gstring = font_shape_gstring(&mut eval, &[input, Value::NIL]).expect("bold shaping");

    assert_ne!(
        regular_gstring.bits(),
        bold_gstring.bits(),
        "the two weights must not share a cached gstring"
    );
    assert_eq!(
        eval.gstring_shape_cache_mut().len(),
        2,
        "the face weight is part of the cache key"
    );
    let width_of = |gstring: Value| {
        gstring
            .as_vector_data()
            .expect("gstring")
            .at(2)
            .as_vector_data()
            .expect("glyph")
            .at(4)
            .as_int()
    };
    assert_eq!(width_of(regular_gstring), Some(7));
    assert_eq!(width_of(bold_gstring), Some(9));
    let header_of = |gstring: Value| gstring.as_vector_data().expect("gstring").at(0);
    let regular_hit = eval
        .composition_gstring_cache_lookup(header_of(regular_gstring))
        .expect("regular header must hit its own entry");
    let bold_hit = eval
        .composition_gstring_cache_lookup(header_of(bold_gstring))
        .expect("bold header must hit its own entry");
    assert_eq!(regular_hit.bits(), regular_gstring.bits());
    assert_eq!(bold_hit.bits(), bold_gstring.bits());
}

#[test]
fn gstring_cache_key_ignores_font_realization_identity() {
    // Two separately opened font objects for the same face carry equal Lisp
    // state but distinct heap payloads: the OTF capability list is rebuilt
    // for every realization, so its identity bits differ.  GNU's key is
    // `equal` over the header (src/composite.c:640-669), so a re-realization
    // of the same font must still hit the first one's shaped gstring.
    crate::test_utils::init_test_tracing();
    let _eval = Context::new(crate::test_utils::unit_runtime());
    let a = opened_font_with_capability(arab_capability());
    let b = opened_font_with_capability(arab_capability());
    assert_ne!(a.bits(), b.bits(), "distinct font objects");
    let header = |font: Value| Value::vector(vec![font, Value::fixnum(0x66)]);
    let key_a = neovm_value::display_vocab::gstring_cache_key_from_header(&header(a))
        .expect("key for the first realization");
    let key_b = neovm_value::display_vocab::gstring_cache_key_from_header(&header(b))
        .expect("key for the second realization");
    assert_eq!(
        key_a, key_b,
        "the same face realized twice must share one cache key"
    );
}

#[test]
fn gstring_cache_key_distinguishes_encoded_field_shapes() {
    // GH #840 R2: compact binary font-field fingerprinting must remain strictly
    // injective across Lisp types, string bytes, and container boundaries
    // without allocating per-field Debug strings.
    crate::test_utils::init_test_tracing();
    let _eval = Context::new(crate::test_utils::unit_runtime());
    let font_with_extra = |val: Value| {
        let mut fields = font_object_property_fields(&RuntimeFace::new("default"), Some(16));
        fields.push(Value::symbol(":extra"));
        fields.push(val);
        let font = finish_opened_font(
            fields,
            None,
            None,
            OpenedFontMetrics::fallback(16),
            None,
            neomacs_display_protocol::font::ResolvedFontIdentity::from_memory(
                neomacs_display_protocol::font::FontBackendKind::Fontconfig,
                "test:fingerprint".to_string(),
                0,
                None,
            ),
        );
        let header = Value::vector(vec![font, Value::fixnum(0x66)]);
        neovm_value::display_vocab::gstring_cache_key_from_header(&header)
            .expect("fingerprintable font object")
    };

    let samples = [
        font_with_extra(Value::NIL),
        font_with_extra(Value::T),
        font_with_extra(Value::fixnum(1)),
        font_with_extra(Value::make_float(1.0)),
        font_with_extra(Value::symbol("a")),
        font_with_extra(Value::string("a")),
        font_with_extra(Value::string("[97]")),
        font_with_extra(Value::string("a,b")),
        font_with_extra(Value::vector(vec![Value::string("a"), Value::string("b")])),
        font_with_extra(Value::vector(vec![Value::string("a,b")])),
        font_with_extra(Value::cons(Value::string("a"), Value::string("b"))),
    ];
    for i in 0..samples.len() {
        for j in (i + 1)..samples.len() {
            assert_ne!(
                samples[i], samples[j],
                "distinct font field shapes at indices {i} and {j} must not collide"
            );
        }
    }
}

#[test]
fn gstring_cache_key_from_font_and_codes_matches_header_inline_and_heap() {
    // GH #840 Wave 5: direct `(font, &[u32])` key construction reuses the
    // immutable `FontObjectData`'s cached `SharedGstringFontIdentity` and
    // stores <= 8 codepoints inline (spilling to heap for > 8) while remaining
    // equal and hash-identical to header-vector key construction.
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    crate::test_utils::init_test_tracing();
    let _eval = Context::new(crate::test_utils::unit_runtime());
    let font = opened_font_with_capability(arab_capability());

    let hash_of = |key: &neovm_value::display_vocab::GstringShapeCacheKey| -> u64 {
        let mut h = DefaultHasher::new();
        key.hash(&mut h);
        h.finish()
    };

    // Inline arm (<= 8 chars)
    let short_codes: [u32; 2] = [0x65, 0x0301];
    let short_header = Value::vector(vec![font, Value::fixnum(0x65), Value::fixnum(0x0301)]);
    let key_direct =
        neovm_value::display_vocab::gstring_cache_key_from_font_and_codes(font, &short_codes)
            .expect("direct short key");
    let key_header = neovm_value::display_vocab::gstring_cache_key_from_header(&short_header)
        .expect("header short key");
    assert_eq!(key_direct, key_header);
    assert_eq!(hash_of(&key_direct), hash_of(&key_header));
    assert!(matches!(
        key_direct.chars,
        neovm_value::display_vocab::GstringChars::Inline { len: 2, .. }
    ));

    // Heap arm (> 8 chars)
    let long_codes: [u32; 10] = [0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A];
    let mut long_header_elems = vec![font];
    long_header_elems.extend(long_codes.iter().map(|&c| Value::fixnum(i64::from(c))));
    let long_header = Value::vector(long_header_elems);
    let long_direct =
        neovm_value::display_vocab::gstring_cache_key_from_font_and_codes(font, &long_codes)
            .expect("direct long key");
    let long_from_header = neovm_value::display_vocab::gstring_cache_key_from_header(&long_header)
        .expect("header long key");
    assert_eq!(long_direct, long_from_header);
    assert_eq!(hash_of(&long_direct), hash_of(&long_from_header));
    assert!(matches!(
        long_direct.chars,
        neovm_value::display_vocab::GstringChars::Heap(_)
    ));
}

#[test]
fn composition_font_pass_answers_like_the_unmemoized_lookup_across_invalidation() {
    // GH #840 Wave 5 memoizes `autocmp_chars`'s font lookup for one layout
    // window's pass. The pass is a value its caller owns (no thread-local
    // state), and a pure cache: every answer equals the unmemoized lookup,
    // after `invalidate` too; separate passes share nothing; a string
    // position never goes through the memo.
    use neovm_text::emacs_core::text_host::TextHost as _;
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("cafe\u{0301}\n");
    eval.obarray_mut()
        .set_symbol_value("auto-composition-mode", Value::T);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "DejaVu Sans Mono",
            None,
            Some("DejaVuSansMono"),
            Some(0x45),
            FontPxProbeResult {
                pixel_size: 14,
                height: 16,
                ascent: 12,
                descent: 4,
                max_width: 8,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        match_char: Some(u32::from('e')),
        ..Default::default()
    }));

    let window = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .selected_window;
    let unmemoized = composition_font_or_frame_at(&mut eval, 4, Value::NIL)
        .expect("GUI frame must resolve a font object");
    let mut pass = composition_font_pass(window);
    for _ in 0..4 {
        assert_eq!(
            eval.composition_font_or_frame_at(Some(&mut pass), 4, Value::NIL),
            Some(unmemoized),
            "a warm pass must answer like the unmemoized lookup"
        );
    }
    <Context as neovm_text::emacs_core::text_host::TextHost>::invalidate_composition_font_pass(
        &mut pass,
    );
    assert_eq!(
        eval.composition_font_or_frame_at(Some(&mut pass), 4, Value::NIL),
        Some(unmemoized),
        "an invalidated pass must rebuild and answer like the unmemoized lookup"
    );
    let mut other = composition_font_pass(window);
    assert_eq!(
        eval.composition_font_or_frame_at(Some(&mut other), 4, Value::NIL),
        Some(unmemoized),
        "a second pass must not depend on the first"
    );
    let string = Value::string("cafe\u{0301}");
    assert_eq!(
        eval.composition_font_or_frame_at(Some(&mut pass), 3, string),
        composition_font_or_frame_at(&mut eval, 3, string),
        "a string position must bypass the pass"
    );
}

/// GH #840 R3 (#21077): mutating the default face or `face-remapping-alist`
/// between `window-body-width nil 'remap` calls must observe the new font,
/// and `(clear-face-cache)` must forward cache invalidation to the display host.
#[test]
fn remapped_default_face_font_observes_face_mutation_and_clear_face_cache() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct ClearTrackingHost {
        clear_calls: Rc<Cell<usize>>,
        resolve_calls: Rc<Cell<usize>>,
    }
    impl neovm_eval::emacs_core::eval::DisplayHost for ClearTrackingHost {
        fn realize_gui_frame(
            &mut self,
            _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(
            &mut self,
            _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }
        fn resolve_frame_font(
            &mut self,
            frame_id: FrameId,
            device_scale: neomacs_display_protocol::geometry::DeviceScale,
            request: FrameFontRequest,
        ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, String> {
            self.resolve_frame_font_query(
                neovm_eval::emacs_core::eval::FrameFontQuery::from_request(
                    frame_id,
                    device_scale,
                    &request,
                ),
            )
        }
        fn resolve_frame_font_query(
            &mut self,
            query: neovm_eval::emacs_core::eval::FrameFontQuery,
        ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, String> {
            self.resolve_calls.set(self.resolve_calls.get() + 1);
            let px = match query.size {
                neovm_eval::emacs_core::eval::FrameFontSize::Pixels(p) => p.get(),
                neovm_eval::emacs_core::eval::FrameFontSize::Points(pt) => {
                    pt.get().round().max(1.0) as u32
                }
                neovm_eval::emacs_core::eval::FrameFontSize::Relative(scale) => {
                    (12.0 * scale.get()).round().max(1.0) as u32
                }
                neovm_eval::emacs_core::eval::FrameFontSize::Default => 12,
            };
            let px_i = px as i32;
            let resolved = resolved_font_match(
                query.family.as_deref().unwrap_or("Monospace"),
                None,
                None,
                None,
                FontPxProbeResult {
                    pixel_size: px,
                    height: px_i + 2,
                    ascent: px_i,
                    descent: 2,
                    max_width: px_i / 2,
                    space_width: px_i / 2,
                    average_width: px_i / 2,
                },
                None,
            );
            Ok(Some(neovm_eval::emacs_core::eval::ResolvedFrameFont {
                height_tenths: (px as i32) * 10,
                font: resolved.font,
            }))
        }
        fn clear_face_cache(&mut self, _thoroughly: bool) {
            self.clear_calls.set(self.clear_calls.get() + 1);
        }
    }

    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);
    let clear_calls = Rc::new(Cell::new(0));
    let resolve_calls = Rc::new(Cell::new(0));
    eval.set_display_host(Box::new(ClearTrackingHost {
        clear_calls: clear_calls.clone(),
        resolve_calls: resolve_calls.clone(),
    }));

    eval.eval_str("(set 'face-remapping-alist '((default (:height 160))))")
        .expect("remap default to 160");
    let first = resolve_current_buffer_remapped_default_face_font(&mut eval, frame_id)
        .expect("resolve 160")
        .expect("font 160");
    assert_eq!(first.font.metrics.pixel_size, 16);

    // Mutating the remapped face between calls must observe the new font immediately.
    eval.eval_str("(set 'face-remapping-alist '((default (:height 240))))")
        .expect("remap default to 240");
    let second = resolve_current_buffer_remapped_default_face_font(&mut eval, frame_id)
        .expect("resolve 240")
        .expect("font 240");
    assert_eq!(second.font.metrics.pixel_size, 24);
    assert_eq!(resolve_calls.get(), 2);

    // `(clear-face-cache)` must forward invalidation to the display host.
    assert_eq!(clear_calls.get(), 0);
    eval.eval_str("(clear-face-cache)")
        .expect("clear-face-cache");
    assert_eq!(clear_calls.get(), 1);
    eval.eval_str("(clear-face-cache t)")
        .expect("clear-face-cache thoroughly");
    assert_eq!(clear_calls.get(), 2);
}

#[test]
fn clear_composition_cache_empties_the_shaped_gstring_table() {
    // GNU `Fclear_composition_cache` replaces the whole gstring table and
    // returns `(clear-face-cache t)` (src/composite.c:697-707), so the next
    // automatic-composition search shapes again instead of reusing a gstring
    // whose font may be gone.
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let font = build_font_object(&RuntimeFace::new("default"));
    eval.font_driver = Some(StubFontDriver::shape(|_eval, gstring, _direction| {
        gstring.set_vector_slot(
            2,
            Value::vector(vec![
                Value::fixnum(0),
                Value::fixnum(1),
                Value::fixnum(0x66),
                Value::fixnum(0x66),
                Value::fixnum(7),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
        );
        gstring.set_vector_slot(3, Value::NIL);
        crate::emacs_core::font::GstringShapeOutcome::Shaped(1)
    }));
    let gstring = neovm_text::emacs_core::composite::composition_get_gstring(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(2),
            font,
            Value::string("fi"),
        ],
    )
    .expect("gstring");
    font_shape_gstring(&mut eval, &[gstring, Value::NIL]).expect("shaping");
    assert_eq!(eval.gstring_shape_cache_mut().len(), 1);
    let face_change_before = eval.face_change_count();
    let result = neovm_text::emacs_core::composite::clear_cache(&mut eval, &[])
        .expect("clear-composition-cache");
    assert!(
        eval.gstring_shape_cache_mut().is_empty(),
        "clear-composition-cache must drop every shaped gstring"
    );
    assert!(
        result.is_nil(),
        "clear-face-cache returns nil (src/xfaces.c Fclear_face_cache)"
    );
    assert!(
        eval.face_change_count() > face_change_before,
        "GNU forces face re-realization after clearing the composition cache"
    );
}

#[test]
fn font_shape_gstring_cache_is_the_sole_edge_across_minor_and_full_gc() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    neovm_eval::test_support::authority::set_gc_stress_for_test(&mut eval, false);
    // Establish the old generation before creating the cache-only young graph.
    eval.gc_collect_exact();
    eval.set_gc_threshold(usize::MAX);

    let build = |eval: &mut Context| {
        neovm_text::emacs_core::composite::composition_get_gstring(
            eval,
            &[
                Value::fixnum(0),
                Value::fixnum(2),
                build_font_object(&RuntimeFace::new("default")),
                Value::string("fi"),
            ],
        )
        .expect("gstring")
    };
    eval.font_driver = Some(StubFontDriver::shape(|_eval, gstring, _direction| {
        gstring.set_vector_slot(
            2,
            Value::vector(vec![
                Value::fixnum(0),
                Value::fixnum(1),
                Value::NIL,
                Value::fixnum(0xF1),
                Value::fixnum(13),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
        );
        gstring.set_vector_slot(3, Value::NIL);
        GstringShapeOutcome::Shaped(1)
    }));

    struct VectorSnapshot {
        identity_bits: usize,
        slot_bits: Vec<usize>,
    }
    let (cached_bits, header_bits, snapshots) = eval.with_gc_inhibited(|eval| {
        let input = build(eval);
        let cached = font_shape_gstring(eval, &[input, Value::NIL]).expect("first shaping");
        let header_bits = cached
            .as_vector_data()
            .expect("cached gstring")
            .first()
            .and_then(|header| {
                Some(
                    header
                        .as_vector_data()?
                        .iter()
                        .map(|value| value.bits())
                        .collect::<Vec<_>>(),
                )
            })
            .expect("cached header");
        let mut pending = vec![cached];
        let mut snapshots = Vec::new();
        while let Some(vector) = pending.pop() {
            let slots = vector.as_vector_data().expect("cached vector graph");
            snapshots.push(VectorSnapshot {
                identity_bits: vector.bits(),
                slot_bits: slots.iter().map(|slot| slot.bits()).collect(),
            });
            pending.extend(slots.iter().filter(|slot| slot.is_vector()));
        }
        (cached.bits(), header_bits, snapshots)
    });
    // Only native integer snapshots escape setup: no Lisp variable, scratch
    // root, callback capture, argument vector or other owner retains the graph.
    assert_eq!(eval.gstring_shape_cache_mut().len(), 1);
    let check_cached_graph = |eval: &Context| {
        // Check allocation membership before any payload access, including on
        // the mutation where the serial cache visitor is removed.
        for snapshot in &snapshots {
            assert!(
                eval.tagged_heap()
                    .retains_veclike(unsafe { Value::from_bits(snapshot.identity_bits) }),
                "cache-only gstring vector was reclaimed"
            );
        }
        for snapshot in &snapshots {
            let vector = unsafe { Value::from_bits(snapshot.identity_bits) };
            let actual: Vec<_> = vector
                .as_vector_data()
                .expect("live cached vector")
                .iter()
                .map(|slot| slot.bits())
                .collect();
            assert_eq!(actual, snapshot.slot_bits, "cached vector slots changed");
        }
    };

    let completed = eval.gc_count_for_test();
    assert!(eval.tagged_heap().should_run_minor(false, false));
    assert!(
        !eval
            .tagged_heap()
            .value_is_old_for_test(unsafe { Value::from_bits(cached_bits) })
    );
    neovm_eval::test_support::authority::set_gc_pending_for_test(&mut eval, true);
    eval.gc_safe_point_exact();
    assert!(
        eval.tagged_heap().sweep_in_progress(),
        "expected deferred minor sweep"
    );
    assert!(!eval.tagged_heap().concurrent_mark_running());
    for _ in 0..10_000 {
        if !eval.tagged_heap().sweep_in_progress() {
            break;
        }
        eval.gc_safe_point_exact();
    }
    assert!(
        !eval.tagged_heap().sweep_in_progress(),
        "minor sweep did not finish"
    );
    assert!(!eval.tagged_heap().mark_in_progress());
    assert_eq!(eval.gc_count_for_test(), completed + 1);
    check_cached_graph(&eval);
    assert!(
        eval.tagged_heap()
            .value_is_old_for_test(unsafe { Value::from_bits(cached_bits) })
    );

    let completed = eval.gc_count_for_test();
    eval.gc_collect_exact();
    assert_eq!(eval.gc_count_for_test(), completed + 1);
    check_cached_graph(&eval);

    eval.with_gc_inhibited(|eval| {
        // `composition-get-gstring` now returns the cached gstring for this
        // header (GNU `gstring_hash_table`), so a fresh input is built
        // directly: the same header elements, a nil ID and no glyphs.
        let header = Value::vector(
            header_bits
                .iter()
                .map(|bits| unsafe { Value::from_bits(*bits) })
                .collect(),
        );
        let fresh = Value::vector(vec![header, Value::NIL]);
        assert_ne!(fresh.bits(), cached_bits, "lookup must use a fresh input");
        let hit = font_shape_gstring(eval, &[fresh, Value::NIL]).expect("same-key hit");
        assert_eq!(hit.bits(), cached_bits, "cache hit must preserve identity");
    });
    assert_eq!(eval.gstring_shape_cache_mut().len(), 1);
    check_cached_graph(&eval);
}

#[test]
fn font_shape_gstring_grows_the_glyph_vector_when_the_shaper_needs_room() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let font = build_font_object(&RuntimeFace::new("default"));
    let gstring = neovm_text::emacs_core::composite::composition_get_gstring(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(2),
            font,
            Value::string("fi"),
        ],
    )
    .expect("gstring");

    // A shaper that first asks for a larger vector, then produces one glyph
    // covering the run — GNU grows the gstring and retries, up to three
    // attempts (src/font.c Ffont_shape_gstring).
    eval.font_driver = Some(StubFontDriver::shape(|_eval, gstring, _direction| {
        use std::cell::Cell;
        use std::rc::Rc;
        thread_local! {
            static ATTEMPTS: Rc<Cell<u32>> = Rc::new(Cell::new(0));
        }
        let attempt = ATTEMPTS.with(|c| {
            let v = c.get();
            c.set(v + 1);
            v
        });
        if attempt == 0 {
            return crate::emacs_core::font::GstringShapeOutcome::NeedLargerGlyphs;
        }
        gstring.set_vector_slot(
            2,
            Value::vector(vec![
                Value::fixnum(0),
                Value::fixnum(1),
                Value::NIL,
                Value::fixnum(0xF1),
                Value::fixnum(13),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
        );
        gstring.set_vector_slot(3, Value::NIL);
        crate::emacs_core::font::GstringShapeOutcome::Shaped(1)
    }));

    let shaped = font_shape_gstring(&mut eval, &[gstring, Value::NIL])
        .expect("growing retry should not signal");
    let slots = shaped.as_vector_data().expect("gstring vector");
    assert!(!slots.at(2).is_nil(), "shaped after growing");
}

#[test]
fn face_font_returns_nil_for_known_faces() {
    crate::test_utils::init_test_tracing();
    let result = call_face_font(|| vec![Value::symbol("default")]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn face_font_accepts_known_string_face() {
    crate::test_utils::init_test_tracing();
    let result = call_face_font(|| vec![Value::string("default")]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn face_font_ignores_optional_arguments_for_known_face() {
    crate::test_utils::init_test_tracing();
    let result = call_face_font(|| vec![Value::symbol("default"), Value::NIL, Value::T]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn face_font_rejects_invalid_face() {
    crate::test_utils::init_test_tracing();
    let result = call_face_font(|| vec![Value::fixnum(1)]);
    assert!(result.is_err());
}

#[test]
fn fontp_too_many_args() {
    crate::test_utils::init_test_tracing();
    let result = fontp(&[Value::NIL, Value::NIL, Value::NIL]);
    assert!(result.is_err());
}

#[test]
fn fontp_no_args() {
    crate::test_utils::init_test_tracing();
    let result = fontp(&[]);
    assert!(result.is_err());
}

#[test]
fn font_get_wrong_arity() {
    crate::test_utils::init_test_tracing();
    assert!(font_get(&[Value::NIL]).is_err());
    assert!(font_get(&[Value::NIL, Value::NIL, Value::NIL]).is_err());
}

#[test]
fn font_put_wrong_arity() {
    crate::test_utils::init_test_tracing();
    assert!(font_put(&[Value::NIL, Value::NIL]).is_err());
}

// GNU font.c:4634-4700 keeps the font driver's shape method installed when
// shaping returns nil. composite.c:982-989 can call it again on later runs.
#[derive(Clone, Copy, Debug)]
enum ShapeFailure {
    Refused,
    RetryLimit,
    Empty,
    NonIntegerCluster,
    InvalidCoverage,
}

fn assert_font_shape_driver_survives(failure: ShapeFailure) {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let font = build_font_object(&RuntimeFace::new("default"));
    eval.font_driver = Some(StubFontDriver::shape(move |_eval, gstring, _direction| {
        let header = gstring.as_vector_data().expect("gstring").at(0);
        let failing =
            header.as_vector_data().expect("header").at(1) == Value::fixnum(i64::from(b'b'));
        let (from, to) = if failing {
            match failure {
                ShapeFailure::Refused => return GstringShapeOutcome::NotShapable,
                ShapeFailure::RetryLimit => return GstringShapeOutcome::NeedLargerGlyphs,
                ShapeFailure::Empty => return GstringShapeOutcome::Shaped(0),
                ShapeFailure::NonIntegerCluster => (Value::NIL, Value::fixnum(2)),
                ShapeFailure::InvalidCoverage => (Value::fixnum(1), Value::fixnum(2)),
            }
        } else {
            (Value::fixnum(0), Value::fixnum(2))
        };
        gstring.set_vector_slot(
            2,
            Value::vector(vec![
                from,
                to,
                Value::NIL,
                Value::fixnum(123),
                Value::fixnum(13),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
        );
        GstringShapeOutcome::Shaped(1)
    }));
    let mut shape = |text: &str| {
        let input = neovm_text::emacs_core::composite::composition_get_gstring(
            &mut eval,
            &[
                Value::fixnum(0),
                Value::fixnum(3),
                font,
                Value::string(text),
            ],
        )
        .expect("valid gstring");
        font_shape_gstring(&mut eval, &[input, Value::NIL]).expect("shaping must not signal")
    };
    assert!(
        shape("bad").is_nil(),
        "{failure:?} must retain GNU's nil result"
    );
    let following = shape("abc");
    assert!(
        following.is_vector(),
        "{failure:?} consumed the installed shape driver"
    );
    let slots = following.as_vector_data().expect("shaped gstring");
    assert!(
        slots.at(1).as_int().is_some(),
        "the following run must enter the shape cache"
    );
    assert_eq!(
        slots.at(2).as_vector_data().expect("glyph").at(3),
        Value::fixnum(123)
    );
    assert!(
        eval.font_driver.is_some(),
        "the driver must remain installed after success"
    );
}

#[test]
fn font_shape_gstring_preserves_driver_after_refusal() {
    assert_font_shape_driver_survives(ShapeFailure::Refused);
}
#[test]
fn font_shape_gstring_preserves_driver_after_retry_limit() {
    assert_font_shape_driver_survives(ShapeFailure::RetryLimit);
}
#[test]
fn font_shape_gstring_preserves_driver_after_empty_shape() {
    assert_font_shape_driver_survives(ShapeFailure::Empty);
}
#[test]
fn font_shape_gstring_preserves_driver_after_noninteger_cluster() {
    assert_font_shape_driver_survives(ShapeFailure::NonIntegerCluster);
}
#[test]
fn font_shape_gstring_preserves_driver_after_invalid_coverage() {
    assert_font_shape_driver_survives(ShapeFailure::InvalidCoverage);
}

struct ListingFontDisplayHost {
    queries: Rc<RefCell<Vec<neovm_eval::emacs_core::eval::FontSpecListQuery>>>,
    fonts: Vec<neovm_eval::emacs_core::eval::ListedFontEntity>,
}

impl DisplayHost for ListingFontDisplayHost {
    fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn list_fonts_for_spec(
        &mut self,
        query: neovm_eval::emacs_core::eval::FontSpecListQuery,
        _: Option<neovm_eval::emacs_core::eval::FontSpecListQuery>,
        maximum: Option<usize>,
        mut filter: Option<&mut neovm_eval::emacs_core::eval::FontListFilter<'_>>,
    ) -> Result<
        Vec<neovm_eval::emacs_core::eval::ListedFontEntity>,
        neovm_eval::emacs_core::eval::FontListError,
    > {
        let driver = query.specification.driver;
        self.queries.borrow_mut().push(query);
        let mut accepted = Vec::new();
        for listed in &self.fonts {
            if maximum.is_some_and(|maximum| accepted.len() >= maximum) {
                break;
            }
            if driver.is_some_and(|driver| listed.font.driver != Some(driver)) {
                continue;
            }
            if let Some(filter) = filter.as_mut() {
                if !filter(listed).map_err(neovm_eval::emacs_core::eval::FontListError::Filter)? {
                    continue;
                }
            }
            accepted.push(listed.clone());
        }
        Ok(accepted)
    }
}

#[test]
fn x_list_fonts_returns_sized_catalog_names_and_filters_ignored_fonts_before_limit() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    let queries = Rc::new(RefCell::new(Vec::new()));
    let listed = |family, weight| neovm_eval::emacs_core::eval::ListedFontEntity {
        font: ResolvedFontSpecMatch {
            coverage_handle: None,
            driver: Some(intern("ftcrhb")),
            family: LispString::from_utf8(family),
            foundry: Some(LispString::from_utf8("SRC")),
            registry: Some(LispString::from_utf8("iso10646-1")),
            file: None,
            weight: Some(weight),
            slant: Some(FontSlant::Normal),
            width: Some(FontWidth::Normal),
            spacing: Some(100),
            postscript_name: None,
            size: Some(neovm_eval::emacs_core::eval::EntityPixelSize::Scalable),
        },
        average_width: Some(0),
    };
    eval.set_display_host(Box::new(ListingFontDisplayHost {
        queries: Rc::clone(&queries),
        fonts: vec![
            listed("Hack", FontWeight::NORMAL),
            listed("Hack", FontWeight::BOLD),
        ],
    }));
    let pattern = Value::string("-SRC-Hack-regular-normal-normal-*-13-*-*-*-*-0-iso10646-1");
    let names = x_list_fonts(
        &mut eval,
        &[pattern, Value::NIL, Value::NIL, Value::fixnum(1)],
    )
    .unwrap();
    let names = list_to_vec(&names).unwrap();
    assert_eq!(names.len(), 1);
    assert_eq!(
        names[0].as_utf8_str(),
        Some("-SRC-Hack-regular-normal-normal-*-13-*-*-*-m-0-iso10646-1")
    );
    let captured = queries.borrow();
    assert_eq!(
        captured[0]
            .foundry
            .as_ref()
            .and_then(LispString::as_utf8_str),
        Some("SRC")
    );
    assert_eq!(captured[0].average_width, Some(0));
    drop(captured);
    eval.set_variable(
        "face-ignored-fonts",
        Value::list(vec![Value::string("-regular-")]),
    );
    let names = x_list_fonts(
        &mut eval,
        &[Value::string("*"), Value::NIL, Value::NIL, Value::fixnum(1)],
    )
    .unwrap();
    let names = list_to_vec(&names).unwrap();
    assert_eq!(names.len(), 1);
    assert!(names[0].as_utf8_str().unwrap().contains("-bold-"));
    let uninterned = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("ftcrhb"));
    let driver_spec = font_spec(&[Value::keyword("type"), uninterned]).unwrap();
    let entities =
        list_fonts_for_pattern(&mut eval, &[driver_spec, Value::NIL, Value::fixnum(1)]).unwrap();
    assert!(list_to_vec(&entities).unwrap().is_empty());
    assert_eq!(
        queries.borrow().last().unwrap().specification.driver,
        uninterned.as_bare_symbol_id()
    );
    let unrestricted = font_spec(&[Value::keyword("type"), Value::NIL]).unwrap();
    list_fonts_for_pattern(&mut eval, &[unrestricted, Value::NIL, Value::fixnum(1)]).unwrap();
    assert_eq!(
        queries.borrow().last().unwrap().specification.driver,
        None,
        "nil means no driver restriction"
    );
    // NUM <= 0 returns before PREFER validation; positive NUM validates it.
    let spec = font_spec(&[]).unwrap();
    for count in [0, -1] {
        assert!(
            list_fonts_for_pattern(
                &mut eval,
                &[spec, Value::NIL, Value::fixnum(count), Value::T]
            )
            .unwrap()
            .is_nil()
        );
    }
    assert!(
        list_fonts_for_pattern(&mut eval, &[spec, Value::NIL, Value::fixnum(1), Value::T]).is_err()
    );
    assert!(
        x_list_fonts(
            &mut eval,
            &[Value::string(
                "-SRC-Hack-unknown-normal-normal-*-13-*-*-*-*-0-iso10646-1"
            )]
        )
        .is_err()
    );
}

#[test]
fn list_fonts_forwards_the_otf_requirement_and_returns_entities() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    let queries = Rc::new(RefCell::new(Vec::new()));
    let listed = neovm_eval::emacs_core::eval::ListedFontEntity {
        font: ResolvedFontSpecMatch {
            coverage_handle: None,
            driver: Some(intern("ftcrhb")),
            family: LispString::from_utf8("Hack"),
            foundry: Some(LispString::from_utf8("SRC")),
            registry: Some(LispString::from_utf8("iso10646-1")),
            file: None,
            weight: Some(FontWeight::NORMAL),
            slant: Some(FontSlant::Normal),
            width: Some(FontWidth::Normal),
            spacing: Some(100),
            postscript_name: None,
            size: Some(neovm_eval::emacs_core::eval::EntityPixelSize::Scalable),
        },
        average_width: Some(0),
    };
    eval.set_display_host(Box::new(ListingFontDisplayHost {
        queries: Rc::clone(&queries),
        fonts: vec![listed],
    }));
    let otf = Value::list(vec![
        Value::symbol("arab"),
        Value::NIL,
        Value::list(vec![Value::symbol("init")]),
    ]);
    let spec = font_spec(&[
        Value::keyword("family"),
        Value::string("Hack"),
        Value::keyword("otf"),
        otf,
    ])
    .unwrap();
    // GNU `list-fonts` is the entity enumeration `find-font` uses, so the
    // public builtin must reach the same host path and carry `:otf`.
    let entities = list_fonts(&mut eval, &[spec]).unwrap();
    assert_eq!(list_to_vec(&entities).unwrap().len(), 1);
    let captured = queries.borrow();
    assert_eq!(
        captured[0].specification.otf,
        Some(
            neovm_eval::emacs_core::eval::data::fontset_state::StoredOtfSpec {
                script: "arab".to_owned(),
                langsys:
                    neovm_eval::emacs_core::eval::data::fontset_state::StoredOtfLangsys::Default,
                gsub: Some(
                    neovm_eval::emacs_core::eval::data::fontset_state::StoredOtfFeatures {
                        required: vec!["init".to_owned()],
                        forbidden: Vec::new(),
                    }
                ),
                gpos: None,
            }
        )
    );
    drop(captured);
    assert!(
        list_fonts(&mut eval, &[spec, Value::NIL, Value::fixnum(0)])
            .unwrap()
            .is_nil()
    );
}

#[test]
fn list_fonts_forwards_the_script_requirement() {
    use neovm_eval::emacs_core::eval::data::fontset_state::{
        ScriptRepresentativeChars, StoredFontScript,
    };

    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_variable(
        "script-representative-chars",
        Value::list(vec![
            Value::cons(
                Value::symbol("arabic"),
                Value::list(vec![Value::fixnum(0x0628), Value::fixnum(0x06C1)]),
            ),
            Value::cons(
                Value::symbol("symbol"),
                Value::vector(vec![Value::fixnum(0x2200), Value::fixnum(0x2203)]),
            ),
        ]),
    );
    let queries = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(ListingFontDisplayHost {
        queries: Rc::clone(&queries),
        fonts: Vec::new(),
    }));

    let arab_spec = font_spec(&[Value::keyword("script"), Value::symbol("arabic")]).unwrap();
    let _ = list_fonts(&mut eval, &[arab_spec]).unwrap();
    let sym_spec = font_spec(&[Value::keyword("script"), Value::symbol("symbol")]).unwrap();
    let _ = list_fonts(&mut eval, &[sym_spec]).unwrap();

    let captured = queries.borrow();
    assert_eq!(captured.len(), 2);
    assert_eq!(
        captured[0].specification.script,
        Some(StoredFontScript {
            name: intern("arabic"),
            representative: ScriptRepresentativeChars::All(vec![0x0628, 0x06C1]),
        })
    );
    assert_eq!(
        captured[1].specification.script,
        Some(StoredFontScript {
            name: intern("symbol"),
            representative: ScriptRepresentativeChars::Any(vec![0x2200, 0x2203]),
        })
    );
}

#[test]
fn listing_xlfd_abbreviations_and_name_replacement_follow_gnu() {
    crate::test_utils::init_test_tracing();
    for (name, family, size) in [
        ("-*-Hack-*", "Hack", Value::NIL),
        ("*-Hack-bold-r-*-13-*", "Hack", Value::fixnum(13)),
        (
            "-SRC-Some-Hyphen-Family-regular-normal-normal-*-13-*-*-*-*-0-iso10646-1",
            "Some-Hyphen-Family",
            Value::fixnum(13),
        ),
        (
            "-SRC-Hack-regular-normal-normal-*-[1 0 0 13]-*-*-*-*-0-iso10646-1",
            "Hack",
            Value::fixnum(13),
        ),
    ] {
        let spec = font_spec(&[Value::keyword("name"), Value::string(name)]).unwrap();
        assert_eq!(
            font_get(&[spec, Value::keyword("family")]).unwrap(),
            Value::symbol(family),
            "{name}"
        );
        assert_eq!(
            font_get(&[spec, Value::keyword("size")]).unwrap(),
            size,
            "{name}"
        );
    }
}

#[test]
fn listing_xlfd_replacement_clears_overwritten_slots_like_gnu() {
    crate::test_utils::init_test_tracing();
    let spec = font_spec(&[
        Value::keyword("family"),
        Value::string("Hack"),
        Value::keyword("foundry"),
        Value::string("SRC"),
        Value::keyword("size"),
        Value::fixnum(17),
        Value::keyword("dpi"),
        Value::fixnum(96),
        Value::keyword("name"),
        Value::string("-*-*-*-*-*-*-*-*-*-*-*-*-*-*"),
    ])
    .unwrap();
    for key in ["family", "foundry", "dpi"] {
        assert!(
            font_get(&[spec, Value::keyword(key)]).unwrap().is_nil(),
            "{key}"
        );
    }
    assert_eq!(
        font_get(&[spec, Value::keyword("size")]).unwrap(),
        Value::fixnum(17)
    );
}

#[test]
fn listing_passes_ignored_policy_to_host_before_registration() {
    crate::test_utils::init_test_tracing();
    struct AcceptanceHost;
    impl DisplayHost for AcceptanceHost {
        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
        fn list_fonts_for_spec(
            &mut self,
            _: neovm_eval::emacs_core::eval::FontSpecListQuery,
            _: Option<neovm_eval::emacs_core::eval::FontSpecListQuery>,
            maximum: Option<usize>,
            filter: Option<&mut neovm_eval::emacs_core::eval::FontListFilter<'_>>,
        ) -> Result<
            Vec<neovm_eval::emacs_core::eval::ListedFontEntity>,
            neovm_eval::emacs_core::eval::FontListError,
        > {
            assert_eq!(
                maximum,
                Some(1),
                "accepted MAX must reach the host unchanged"
            );
            assert!(
                filter.is_some(),
                "ignored policy must precede native handle registration"
            );
            Err(neovm_eval::emacs_core::eval::FontListError::Filter(signal(
                "invalid-regexp",
                vec![Value::string("bounded-listing-policy")],
            )))
        }
    }
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(AcceptanceHost));
    eval.set_variable("face-ignored-fonts", Value::list(vec![Value::string("[")]));
    let actual = list_fonts_for_pattern(
        &mut eval,
        &vec![font_spec(&[]).unwrap(), Value::NIL, Value::fixnum(1)],
    )
    .unwrap_err();
    let neovm_value::error::FlowRef::Signal(signal) = actual.kind() else {
        panic!("expected original invalid-regexp signal");
    };
    assert_eq!(signal.symbol, intern("invalid-regexp"));
    assert_eq!(signal.data.len(), 1);
    assert_eq!(signal.data[0].as_utf8_str(), Some("bounded-listing-policy"));
}

#[test]
fn listing_xlfd_numeric_overflow_keeps_gnu_condition_and_original_digits() {
    crate::test_utils::init_test_tracing();
    for digits in [
        "2305843009213693952",
        "9223372036854775807",
        "0000002305843009213693952",
        "9999999999999999999999999999999999999999",
    ] {
        let error = font_spec(&[
            Value::keyword("name"),
            Value::string(format!("*-{digits}-*")),
        ])
        .unwrap_err();
        let neovm_value::error::FlowRef::Signal(signal) = error.kind() else {
            panic!("expected overflow signal");
        };
        assert_eq!(signal.symbol, intern("overflow-error"), "{digits}");
        assert_eq!(signal.data.len(), 1, "{digits}");
        assert_eq!(signal.data[0].as_utf8_str(), Some(digits));
    }
    // Complete XLFD foundry/family fields are forced symbols, even when
    // their spelling is a digit-only token beyond the numeric limit.
    let literal = font_spec(&[Value::keyword("name"), Value::string("-9999999999999999999999999999999999999999-9223372036854775808-regular-normal-normal-*-13-*-*-*-*-0-iso10646-1")]).unwrap();
    assert_eq!(
        font_get(&[literal, Value::keyword("foundry")]).unwrap(),
        Value::symbol("9999999999999999999999999999999999999999")
    );
    assert_eq!(
        font_get(&[literal, Value::keyword("family")]).unwrap(),
        Value::symbol("9223372036854775808")
    );
    // Pinned GNU's signed accumulation followed by fixnum tagging wraps this
    // exact i64 boundary to zero; do not replace it with a generic parse error.
    let wrapped = font_spec(&[
        Value::keyword("name"),
        Value::string("*-9223372036854775808-*"),
    ])
    .unwrap();
    assert_eq!(
        font_get(&[wrapped, Value::keyword("size")]).unwrap(),
        Value::fixnum(0)
    );
    for digits in [
        "2305843009213693951",
        "0000002305843009213693951",
        "0000000000000000000000000",
    ] {
        assert!(
            font_spec(&[
                Value::keyword("name"),
                Value::string(format!("*-{digits}-*"))
            ])
            .is_ok(),
            "{digits}"
        );
    }
}

/// GNU registers font drivers only on window-system frames, and
/// `list-fonts`, `find-font` and `font-family-list` walk the frame's
/// `font_driver_list` (src/font.c).  A terminal frame in a process whose
/// font host serves a GUI frame (a daemon with a `-nw` client) therefore
/// lists nothing, and the host is never asked on its behalf.
#[test]
fn font_listing_on_a_terminal_frame_never_reaches_the_process_font_host() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let gui = ensure_selected_gui_frame(&mut eval);
    let buffer = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let tty = eval
        .frame_manager_mut()
        .create_frame("tty-client", 80, 24, buffer);
    let spec =
        font_spec(&[Value::keyword("family"), Value::string("Alpha Mono")]).expect("font spec");

    let requested_frame = Rc::new(RefCell::new(None));
    eval.set_display_host(Box::new(FontFamilyListDisplayHost {
        requested_frame: Rc::clone(&requested_frame),
        families: vec![AvailableFontFamilyName::from_utf8("Alpha Mono").expect("family")],
    }));
    assert!(
        font_family_list(&mut eval, &[Value::make_frame(tty.0)])
            .unwrap()
            .is_nil()
    );
    assert_eq!(
        *requested_frame.borrow(),
        None,
        "font-family-list asked the host"
    );
    assert!(
        !font_family_list(&mut eval, &[Value::make_frame(gui.0)])
            .unwrap()
            .is_nil(),
        "the GUI frame keeps its drivers"
    );

    let last_request = Rc::new(RefCell::new(None));
    eval.set_display_host(Box::new(CapturingFindFontDisplayHost {
        last_request: Rc::clone(&last_request),
        matched: None,
    }));
    assert!(
        find_font(&mut eval, &[spec, Value::make_frame(tty.0)])
            .unwrap()
            .is_nil()
    );
    assert!(last_request.borrow().is_none(), "find-font asked the host");

    let queries = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(ListingFontDisplayHost {
        queries: Rc::clone(&queries),
        fonts: Vec::new(),
    }));
    assert!(
        list_fonts(&mut eval, &[spec, Value::make_frame(tty.0)])
            .unwrap()
            .is_nil()
    );
    assert!(queries.borrow().is_empty(), "list-fonts asked the host");
    // Argument checks still precede the empty driver walk.
    for (args, predicate) in [
        (
            vec![Value::fixnum(1), Value::make_frame(tty.0)],
            "font-spec",
        ),
        (vec![spec, Value::make_frame(tty.0), Value::T], "fixnump"),
        (
            vec![spec, Value::make_frame(tty.0), Value::NIL, Value::T],
            "font-spec",
        ),
    ] {
        match list_fonts(&mut eval, &args).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(sig.data[0], Value::symbol(predicate));
            }
            other => panic!("expected {predicate}, got {other:?}"),
        }
    }
}

/// `Ffind_font` is `Flist_fonts (FONT-SPEC, FRAME, 1, nil)`, whose
/// `decode_live_frame` runs before `CHECK_FONT_SPEC`.
#[test]
fn find_font_decodes_frame_before_checking_the_spec() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    match find_font(&mut eval, &[Value::fixnum(1), Value::fixnum(42)]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("frame-live-p"));
        }
        other => panic!("expected frame-live-p, got {other:?}"),
    }
}

/// GNU `Fx_list_fonts` checks `check_window_system (NULL)`: an open display
/// connection anywhere in the process.  A daemon with a GUI connection
/// accepts the call from a selected `-nw` frame, then lists for that TTY
/// and finds nothing; without any connection the call still signals.
#[test]
fn x_list_fonts_from_a_terminal_frame_needs_a_display_not_a_gui_selected_frame() {
    use crate::emacs_core::terminal::pure::{
        TerminalRuntimeConfig, configure_terminal_runtime, reset_terminal_runtime,
        reset_terminal_thread_locals,
    };
    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let tty = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(tty)
        .unwrap()
        .set_window_system(None);
    eval.set_variable("initial-window-system", Value::NIL);
    eval.set_variable("window-system", Value::NIL);
    match crate::emacs_core::display::builtin_x_list_fonts(&mut eval, &[Value::string("*")])
        .kinded()
    {
        Err(FlowKind::Signal(sig)) => assert_eq!(
            sig.data,
            vec![Value::string(
                "Window system is not in use or not initialized"
            )]
        ),
        other => panic!("expected no window system, got {other:?}"),
    }

    configure_terminal_runtime(TerminalRuntimeConfig::window_system(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":97",
        )
        .unwrap(),
    ));
    let queries = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(ListingFontDisplayHost {
        queries: Rc::clone(&queries),
        fonts: Vec::new(),
    }));
    assert!(
        crate::emacs_core::display::builtin_x_list_fonts(&mut eval, &[Value::string("*")])
            .unwrap()
            .is_nil()
    );
    assert!(queries.borrow().is_empty());
}

#[test]
fn x_list_fonts_terminal_frame_skips_the_process_wide_catalog() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let tty = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(tty)
        .unwrap()
        .set_window_system(None);
    eval.set_variable("initial-window-system", Value::symbol("x"));
    let queries = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(ListingFontDisplayHost {
        queries: Rc::clone(&queries),
        fonts: Vec::new(),
    }));
    let names =
        crate::emacs_core::display::builtin_x_list_fonts(&mut eval, &[Value::string("*")]).unwrap();
    assert!(names.is_nil());
    assert!(
        queries.borrow().is_empty(),
        "a TTY must not enumerate the GUI host catalog"
    );
    for (args, predicate) in [
        (vec![Value::NIL], "stringp"),
        (
            vec![
                Value::string("*"),
                Value::NIL,
                Value::NIL,
                Value::fixnum(-1),
            ],
            "wholenump",
        ),
        (
            vec![
                Value::string("*"),
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::T,
            ],
            "fixnump",
        ),
        (
            vec![Value::string("*"), Value::NIL, Value::fixnum(42)],
            "frame-live-p",
        ),
    ] {
        match crate::emacs_core::display::builtin_x_list_fonts(&mut eval, &args).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(sig.data[0], Value::symbol(predicate));
            }
            other => panic!("expected {predicate}, got {other:?}"),
        }
    }
    assert!(x_list_fonts(&mut eval, &[Value::string("-invalid-")]).is_err());
    assert!(queries.borrow().is_empty());
}

#[test]
fn x_list_fonts_tty_designator_defaults_to_selected_frame_and_clears_face() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let tty = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(tty)
        .unwrap()
        .set_window_system(None);
    let buffer = eval.edit.buffers.create_buffer("*font-frame-routing*");
    let gui = eval
        .frame_manager_mut()
        .create_frame("GUI font frame", 800, 600, buffer);
    eval.frame_manager_mut()
        .get_mut(gui)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    eval.frame_manager_mut().select_frame(tty);
    let queries = Rc::new(RefCell::new(Vec::new()));
    eval.set_display_host(Box::new(ListingFontDisplayHost {
        queries: Rc::clone(&queries),
        fonts: Vec::new(),
    }));
    x_list_fonts(
        &mut eval,
        &[Value::string("*"), Value::NIL, Value::make_frame(gui.0)],
    )
    .unwrap();
    assert_eq!(queries.borrow().last().unwrap().specification.frame_id, gui);
    x_list_fonts(
        &mut eval,
        &[Value::string("*"), Value::NIL, Value::make_frame(tty.0)],
    )
    .unwrap();
    assert_eq!(
        queries.borrow().len(),
        1,
        "selected TTY still has no native catalog"
    );
    eval.frame_manager_mut().select_frame(gui);
    x_list_fonts(
        &mut eval,
        &[
            Value::string("*"),
            Value::T,
            Value::make_frame(tty.0),
            Value::fixnum(1),
            Value::fixnum(-1),
        ],
    )
    .unwrap();
    let captured = queries.borrow();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[1].specification.frame_id, gui);
    assert_eq!(
        captured[1].size, None,
        "TTY redirection clears FACE size matching"
    );
    assert_eq!(
        captured[1].average_width, None,
        "WIDTH is ignored once FACE is cleared"
    );
}

#[path = "focused_listing_followup_test.rs"]
mod focused_listing_followup_test;

fn assert_listing_complete_point_cases(cases: &[(&str, Option<f64>)]) {
    for &(point, expected) in cases {
        let name = format!("-SRC-Hack-regular-normal-normal-*-*-{point}-*-*-*-0-iso10646-1");
        let spec = font_spec(&[Value::keyword("name"), Value::string(name)]).unwrap();
        let size = font_get(&[spec, Value::keyword("size")]).unwrap();
        if let Some(expected) = expected {
            assert!(size.is_float(), "{point}: {size:?}");
            assert_eq!(size.xfloat(), expected, "{point}");
        } else {
            assert!(size.is_nil(), "{point}: {size:?}");
        }
    }
}

#[test]
fn listing_complete_xlfd_point_field_parses_representable_prefixes() {
    crate::test_utils::init_test_tracing();
    assert_listing_complete_point_cases(&[
        ("130x", Some(13.0)),
        ("000130x", Some(13.0)),
        ("x130", None),
        ("2147483647", Some(214748364.7)),
    ]);
    // The separate pixel and abbreviated-number lanes keep font_intern_prop's
    // strict fixnum overflow rather than adopting complete point-field atoi.
    for name in [
        "*-2305843009213693952-*",
        "-SRC-Hack-regular-normal-normal-*-2305843009213693952-130x-*-*-*-0-iso10646-1",
    ] {
        let error = font_spec(&[Value::keyword("name"), Value::string(name)]).unwrap_err();
        let neovm_value::error::FlowRef::Signal(signal) = error.kind() else {
            panic!("expected overflow signal");
        };
        assert_eq!(signal.symbol, intern("overflow-error"));
        assert_eq!(signal.data.len(), 1);
        assert_eq!(signal.data[0].as_utf8_str(), Some("2305843009213693952"));
    }
}

// These expectations were observed against pinned GNU on 64-bit glibc.
// Other libc implementations and 32-bit C longs need their own evidence.
#[cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]
#[test]
fn listing_complete_xlfd_point_field_overflow_matches_64_bit_glibc() {
    crate::test_utils::init_test_tracing();
    assert_listing_complete_point_cases(&[
        ("2147483648", None),
        ("4294967296", Some(0.0)),
        ("4294967426", Some(13.0)),
        ("2305843009213693951", None),
        ("2305843009213693952", Some(0.0)),
        ("9223372036854775807", None),
        ("9223372036854775808", None),
        ("9999999999999999999999999999999999999999", None),
    ]);
}

// --- GNU `font_prop_validate_otf` (src/font.c:666-700) ---

fn otf_spec_value(script: &'static str, rest: Vec<Value>) -> Value {
    let mut items = vec![Value::symbol(script)];
    items.extend(rest);
    Value::list(items)
}

fn otf_feature_list(features: &[&'static str]) -> Value {
    Value::list(features.iter().map(|tag| Value::symbol(*tag)).collect())
}

fn assert_invalid_otf(value: Value) {
    let error = font_spec(&[Value::keyword("otf"), value]).unwrap_err();
    let neovm_value::error::FlowRef::Signal(signal) = error.kind() else {
        panic!("expected a signal for malformed :otf");
    };
    assert_eq!(signal.symbol, intern("error"));
    assert_eq!(signal.data.len(), 2);
    assert_eq!(signal.data[0].as_utf8_str(), Some("invalid font property"));
    let pair = signal.data[1];
    assert!(pair.is_cons());
    assert_eq!(pair.cons_car(), Value::keyword("otf"));
    assert_eq!(pair.cons_cdr(), value);
}

#[test]
fn font_spec_otf_accepts_every_gnu_shape() {
    crate::test_utils::init_test_tracing();
    let gsub = otf_feature_list(&["init", "medi"]);
    let gpos = otf_feature_list(&["kern"]);
    let accepted = vec![
        otf_spec_value("arab", vec![]),
        otf_spec_value("arab", vec![Value::NIL]),
        otf_spec_value("arab", vec![Value::symbol("URD "), gsub.clone()]),
        otf_spec_value("arab", vec![Value::NIL, gsub.clone(), gpos.clone()]),
        otf_spec_value("arab", vec![Value::NIL, Value::NIL, gpos.clone()]),
        // `nil` separates required from forbidden features.
        otf_spec_value(
            "arab",
            vec![
                Value::NIL,
                Value::list(vec![
                    Value::symbol("init"),
                    Value::NIL,
                    Value::symbol("liga"),
                ]),
            ],
        ),
    ];
    for value in accepted {
        let spec = font_spec(&[Value::keyword("otf"), value]).expect("GNU-valid :otf");
        assert_eq!(
            font_get(&[spec, Value::keyword("otf")]).unwrap(),
            value,
            "font-get must return the stored :otf value unchanged"
        );
    }
}

#[test]
fn font_spec_otf_rejects_malformed_shapes_with_gnu_error_data() {
    crate::test_utils::init_test_tracing();
    let symbol_item = Value::list(vec![Value::symbol("init")]);
    let malformed = vec![
        Value::fixnum(1),
        Value::list(vec![Value::string("arab")]),
        Value::cons(Value::symbol("arab"), Value::symbol("tail")),
        otf_spec_value(
            "arab",
            vec![Value::NIL, Value::list(vec![Value::string("init")])],
        ),
        otf_spec_value("arab", vec![Value::NIL, Value::fixnum(1)]),
        otf_spec_value(
            "arab",
            vec![
                Value::NIL,
                Value::cons(Value::symbol("init"), Value::symbol("tail")),
            ],
        ),
        otf_spec_value("arab", vec![Value::NIL, symbol_item, Value::fixnum(1)]),
    ];
    for value in malformed {
        assert_invalid_otf(value);
    }
}

#[test]
fn font_spec_otf_reproduces_the_second_slot_validation_quirk() {
    crate::test_utils::init_test_tracing();
    // GNU re-tests XCAR (val) instead of the LANGSYS element, so a non-symbol
    // LANGSYS is accepted by `font-spec` even though no font can match it.
    for langsys in [
        Value::string("URD "),
        Value::fixnum(7),
        Value::list(vec![Value::symbol("x")]),
    ] {
        let value = otf_spec_value("arab", vec![langsys, otf_feature_list(&["init"])]);
        font_spec(&[Value::keyword("otf"), value])
            .expect("GNU accepts a non-symbol LANGSYS through the XCAR quirk");
    }
}

#[test]
fn font_spec_otf_accepts_nil() {
    crate::test_utils::init_test_tracing();
    // GNU's font_prop_validate returns a nil VAL before any validator runs.
    let spec = font_spec(&[Value::keyword("otf"), Value::NIL]).expect("nil :otf is accepted");
    assert!(font_get(&[spec, Value::keyword("otf")]).unwrap().is_nil());
    let empty = font_spec(&[]).unwrap();
    assert!(
        font_put(&[empty, Value::keyword("otf"), Value::NIL])
            .unwrap()
            .is_nil()
    );
}

#[test]
fn font_put_otf_validates_like_font_spec() {
    crate::test_utils::init_test_tracing();
    let spec = font_spec(&[]).unwrap();
    let value = otf_spec_value("arab", vec![Value::NIL, otf_feature_list(&["init"])]);
    assert_eq!(
        font_put(&[spec, Value::keyword("otf"), value]).unwrap(),
        value
    );
    let spec = font_spec(&[]).unwrap();
    let error = font_put(&[
        spec,
        Value::keyword("otf"),
        Value::list(vec![Value::fixnum(1)]),
    ])
    .unwrap_err();
    let neovm_value::error::FlowRef::Signal(signal) = error.kind() else {
        panic!("expected invalid font property signal");
    };
    assert_eq!(signal.symbol, intern("error"));
    assert_eq!(signal.data.len(), 2);
}

// --- GNU `font_match_p` (`src/font.c:2433-2540`) :otf arm ---

fn call_font_match_p(args: Vec<Value>) -> EvalResult {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    font_match_p(&mut eval, &args)
}

fn otf_side(
    entries: &[(&str, &[(Option<&str>, &[&str])])],
) -> neovm_eval::emacs_core::eval::OtfSideCapability {
    entries
        .iter()
        .map(|(script, lang_syses)| {
            (
                (*script).to_owned(),
                lang_syses
                    .iter()
                    .map(|(tag, features)| {
                        (
                            tag.map(str::to_owned),
                            features.iter().map(|tag| (*tag).to_owned()).collect(),
                        )
                    })
                    .collect(),
            )
        })
        .collect()
}

fn opened_font_with_capability(capability: FontOtfCapability) -> Value {
    let fields = font_object_property_fields(&RuntimeFace::new("default"), Some(16));
    finish_opened_font(
        fields,
        None,
        None,
        OpenedFontMetrics::fallback(16),
        Some(std::sync::Arc::new(capability)),
        neomacs_display_protocol::font::ResolvedFontIdentity::from_memory(
            neomacs_display_protocol::font::FontBackendKind::Fontconfig,
            "test:otf".to_string(),
            0,
            None,
        ),
    )
}

fn arab_capability() -> FontOtfCapability {
    FontOtfCapability {
        gsub: otf_side(&[(
            "arab",
            &[(None, &["init", "fina"]), (Some("URD "), &["fina", "rtlm"])],
        )]),
        gpos: otf_side(&[("arab", &[(None, &["kern"])])]),
    }
}

#[test]
fn font_match_p_checks_gsub_and_gpos_features_on_opened_fonts() {
    crate::test_utils::init_test_tracing();
    let font = opened_font_with_capability(arab_capability());
    let cases = [
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::NIL,
                Value::list(vec![Value::symbol("init")]),
            ]),
            true,
        ),
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::NIL,
                Value::list(vec![Value::symbol("zzzz")]),
            ]),
            false,
        ),
        (
            Value::list(vec![
                Value::symbol("zzzz"),
                Value::NIL,
                Value::list(vec![Value::symbol("init")]),
            ]),
            false,
        ),
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::NIL,
                Value::NIL,
                Value::list(vec![Value::symbol("kern")]),
            ]),
            true,
        ),
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::NIL,
                Value::NIL,
                Value::list(vec![Value::symbol("mark")]),
            ]),
            false,
        ),
        // A forbidden feature present in GSUB rejects the font.
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::NIL,
                Value::list(vec![
                    Value::symbol("init"),
                    Value::NIL,
                    Value::symbol("fina"),
                ]),
            ]),
            false,
        ),
        // A forbidden feature absent from GSUB still matches.
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::NIL,
                Value::list(vec![
                    Value::symbol("init"),
                    Value::NIL,
                    Value::symbol("zzzz"),
                ]),
            ]),
            true,
        ),
        // A named langsys must exist and carries its own features.
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::symbol("URD "),
                Value::list(vec![Value::symbol("rtlm")]),
            ]),
            true,
        ),
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::symbol("ZZZ "),
                Value::list(vec![Value::symbol("init")]),
            ]),
            false,
        ),
        // Missing script fails even when the feature list is negative-only.
        (
            Value::list(vec![
                Value::symbol("zzzz"),
                Value::NIL,
                Value::list(vec![Value::NIL, Value::symbol("zzzz")]),
            ]),
            false,
        ),
        // Uninterned symbols cannot `eq`-match canonical OpenType tags: rejected
        // in script/langsys/positive-feature slots, accepted in negative-feature slots.
        (
            Value::list(vec![
                Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("arab")),
                Value::NIL,
                Value::list(vec![Value::symbol("init")]),
            ]),
            false,
        ),
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("URD ")),
                Value::list(vec![Value::symbol("rtlm")]),
            ]),
            false,
        ),
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::NIL,
                Value::list(vec![Value::from_sym_id(
                    neovm_value::intern::make_uninterned_symbol("init"),
                )]),
            ]),
            false,
        ),
        (
            Value::list(vec![
                Value::symbol("arab"),
                Value::NIL,
                Value::list(vec![
                    Value::NIL,
                    Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("init")),
                ]),
            ]),
            true,
        ),
    ];
    for (otf, expected) in cases {
        let spec = font_spec(&[Value::keyword("otf"), otf]).unwrap();
        assert_eq!(
            call_font_match_p(vec![spec, font]).unwrap(),
            if expected { Value::T } else { Value::NIL },
            "{otf:?}"
        );
    }

    // When a script has no default (nil) langsys, a nil langsys spec falls back
    // to the first named langsys entry (GNU `src/font.c:2372-2374`).
    let named_only_font = opened_font_with_capability(FontOtfCapability {
        gsub: otf_side(&[("arab", &[(Some("URD "), &["rtlm"])])]),
        gpos: Vec::new(),
    });
    let fallback_spec = font_spec(&[
        Value::keyword("otf"),
        Value::list(vec![
            Value::symbol("arab"),
            Value::NIL,
            Value::list(vec![Value::symbol("rtlm")]),
        ]),
    ])
    .unwrap();
    assert_eq!(
        call_font_match_p(vec![fallback_spec, named_only_font]).unwrap(),
        Value::T
    );
}

#[test]
fn font_match_p_applies_otf_only_to_opened_font_objects() {
    crate::test_utils::init_test_tracing();
    let entity = build_font_entity_for_spec_match(&ResolvedFontSpecMatch {
        coverage_handle: None,
        driver: None,
        family: LispString::from_utf8("Hack"),
        foundry: None,
        registry: Some(LispString::from_utf8("iso10646-1")),
        file: None,
        weight: Some(FontWeight::NORMAL),
        slant: Some(FontSlant::Normal),
        width: Some(FontWidth::Normal),
        spacing: None,
        postscript_name: None,
        size: None,
    });
    let otf_only = font_spec(&[
        Value::keyword("otf"),
        Value::list(vec![Value::symbol("arab")]),
    ])
    .unwrap();
    // GNU requires FONT_OBJECT_P for the :otf arm.
    assert!(call_font_match_p(vec![otf_only, entity]).unwrap().is_nil());

    let named = font_spec(&[Value::keyword("family"), Value::string("Hack")]).unwrap();
    assert_eq!(call_font_match_p(vec![named, entity]).unwrap(), Value::T);
    let other = font_spec(&[Value::keyword("family"), Value::string("Other")]).unwrap();
    assert!(call_font_match_p(vec![other, entity]).unwrap().is_nil());
    assert_eq!(
        call_font_match_p(vec![font_spec(&[]).unwrap(), entity]).unwrap(),
        Value::T
    );
}

#[test]
fn font_match_p_rejects_a_missing_capability_for_otf_specs() {
    crate::test_utils::init_test_tracing();
    let font = build_font_object(&RuntimeFace::new("default"));
    let spec = font_spec(&[
        Value::keyword("otf"),
        Value::list(vec![Value::symbol("arab"), Value::NIL, Value::NIL]),
    ])
    .unwrap();
    assert!(call_font_match_p(vec![spec, font]).unwrap().is_nil());
}

#[test]
fn font_match_p_validates_font_arguments_like_gnu() {
    crate::test_utils::init_test_tracing();
    let spec = font_spec(&[]).unwrap();
    let error = call_font_match_p(vec![spec, Value::fixnum(1)]).unwrap_err();
    let neovm_value::error::FlowRef::Signal(signal) = error.kind() else {
        panic!("expected wrong-type-argument");
    };
    assert_eq!(signal.symbol, intern("wrong-type-argument"));
    assert_eq!(signal.data[0], Value::symbol("font"));
    let error = call_font_match_p(vec![Value::fixnum(1), spec]).unwrap_err();
    let neovm_value::error::FlowRef::Signal(signal) = error.kind() else {
        panic!("expected wrong-type-argument");
    };
    assert_eq!(signal.symbol, intern("wrong-type-argument"));
    assert_eq!(signal.data[0], Value::symbol("font-spec"));
}

#[test]
fn font_get_returns_the_driver_capability_for_opened_fonts() {
    crate::test_utils::init_test_tracing();
    let capability = arab_capability();
    let font = opened_font_with_capability(capability.clone());
    let expected = otf_capability_to_lisp(&capability).cons_cdr();
    assert_eq!(font_get(&[font, Value::keyword("otf")]).unwrap(), expected);
    let plain = build_font_object(&RuntimeFace::new("default"));
    assert!(font_get(&[plain, Value::keyword("otf")]).unwrap().is_nil());
    let stored = Value::list(vec![Value::symbol("arab")]);
    let spec = font_spec(&[Value::keyword("otf"), stored]).unwrap();
    assert_eq!(font_get(&[spec, Value::keyword("otf")]).unwrap(), stored);
}

#[test]
fn font_get_combining_capability_matches_gnu_driver_contract() {
    use neomacs_display_protocol::font::{FontBackendKind, ResolvedFontIdentity};
    use neovm_value::tagged::header::{FontObjectData, FontObjectMetrics};
    use std::num::NonZeroU32;

    crate::test_utils::init_test_tracing();
    let make_opened = |backend: FontBackendKind| {
        let fields = vec![
            Value::keyword("font-object"),
            Value::keyword("family"),
            Value::symbol("TestFamily"),
            Value::keyword("size"),
            Value::fixnum(14),
        ];
        let identity = ResolvedFontIdentity::from_platform_file_with_variations(
            backend,
            "/tmp/test-combining-capability.ttf",
            0,
            None,
            Vec::new(),
        );
        Value::make_font(FontObjectData::new(
            fields.into(),
            FontObjectMetrics {
                pixel_size: 14,
                height: 16,
                max_width: 8,
                ascent: 12,
                descent: 4,
                space_width: 8,
                average_width: 8,
            },
            NonZeroU32::new(14).unwrap(),
            None,
            identity,
        ))
    };

    // GNU `src/font.c:4265-4269`, `src/hbfont.c:609-612`, `src/w32uniscribe.c:1621`:
    // Linux (`ftcrhb`) and Windows (`harfbuzz`) report `t`; macOS (`mac-ct`) reports `nil`.
    assert_eq!(
        font_get(&[
            make_opened(FontBackendKind::Fontconfig),
            Value::keyword("combining-capability")
        ])
        .unwrap(),
        Value::T,
        "Linux ftcrhb font objects must advertise :combining-capability t"
    );
    assert_eq!(
        font_get(&[
            make_opened(FontBackendKind::DirectWrite),
            Value::keyword("combining-capability")
        ])
        .unwrap(),
        Value::T,
        "Windows harfbuzz font objects must advertise :combining-capability t"
    );
    assert_eq!(
        font_get(&[
            make_opened(FontBackendKind::CoreText),
            Value::keyword("combining-capability")
        ])
        .unwrap(),
        Value::NIL,
        "macOS mac-ct font objects must advertise :combining-capability nil"
    );
    let spec = font_spec(&[Value::keyword("family"), Value::string("TestFamily")]).unwrap();
    assert_eq!(
        font_get(&[spec, Value::keyword("combining-capability")]).unwrap(),
        Value::NIL,
        "font-specs must not synthesize :combining-capability"
    );
}

#[test]
fn coretext_opened_fonts_omit_otf_capability_like_gnu_mac_ct() {
    use neomacs_display_protocol::font::{FontBackendKind, ResolvedFontIdentity};
    use neovm_value::tagged::header::{FontObjectData, FontObjectMetrics};
    use std::num::NonZeroU32;
    use std::sync::Arc;

    crate::test_utils::init_test_tracing();
    let capability = arab_capability();
    let make_opened = |backend: FontBackendKind| {
        let fields = vec![
            Value::keyword("font-object"),
            Value::keyword("family"),
            Value::symbol("TestFamily"),
            Value::keyword("name"),
            Value::string("-Test-TestFamily-regular-normal-normal-*-14-*-*-*-p-0-iso10646-1"),
            Value::keyword("full-name"),
            Value::string("TestFamily:pixelsize=14"),
            Value::keyword("file"),
            Value::string("/tmp/test-otf-capability.ttf"),
            Value::keyword("size"),
            Value::fixnum(14),
        ];
        let identity = ResolvedFontIdentity::from_platform_file_with_variations(
            backend,
            "/tmp/test-otf-capability.ttf",
            0,
            None,
            Vec::new(),
        );
        Value::make_font(FontObjectData::new(
            fields.into(),
            FontObjectMetrics {
                pixel_size: 14,
                height: 16,
                max_width: 8,
                ascent: 12,
                descent: 4,
                space_width: 8,
                average_width: 8,
            },
            NonZeroU32::new(14).unwrap(),
            Some(Arc::new(capability.clone())),
            identity,
        ))
    };

    // GNU `src/macfont.m:1773-1790` + `src/font.c:2528, 4258-4264, 5330, 5688`:
    // `macfont_driver.otf_capability == NULL`, so macOS (`CoreText`) opened
    // fonts return `(nil . nil)` for `(font-get font :otf)`, `nil` for
    // `font-info` slot 13 and `query-font` slot 8, and `nil` for `font-match-p`
    // on `:otf` specs.
    let coretext_font = make_opened(FontBackendKind::CoreText);
    assert_eq!(
        font_get(&[coretext_font, Value::keyword("otf")]).unwrap(),
        Value::cons(Value::NIL, Value::NIL),
        "macOS CoreText opened font must return (nil . nil) for (font-get font :otf)"
    );
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let _fid = ensure_selected_gui_frame(&mut eval);
    let ct_info = font_info(&mut eval, &[coretext_font]).unwrap();
    let ct_info_vec = ct_info.as_vector_data().expect("font-info vector");
    assert_eq!(
        ct_info_vec.at(13),
        Value::NIL,
        "macOS CoreText font-info slot 13 must be nil"
    );
    let ct_query = query_font(&mut eval, &[coretext_font]).unwrap();
    let ct_query_vec = ct_query.as_vector_data().expect("query-font vector");
    assert_eq!(
        ct_query_vec.at(8),
        Value::NIL,
        "macOS CoreText query-font slot 8 must be nil"
    );
    let arab_spec = font_spec(&[
        Value::keyword("otf"),
        Value::list(vec![
            Value::symbol("arab"),
            Value::NIL,
            Value::list(vec![Value::symbol("init")]),
        ]),
    ])
    .unwrap();
    assert_eq!(
        font_match_p(&mut eval, &[arab_spec, coretext_font]).unwrap(),
        Value::NIL,
        "macOS CoreText opened font must return nil for (font-match-p :otf font)"
    );

    // Linux (`Fontconfig`) and Windows (`DirectWrite`) continue to expose OTF.
    for backend in [FontBackendKind::Fontconfig, FontBackendKind::DirectWrite] {
        let font = make_opened(backend);
        let expected_pair = otf_capability_to_lisp(&capability).cons_cdr();
        assert_eq!(
            font_get(&[font, Value::keyword("otf")]).unwrap(),
            expected_pair,
            "{backend:?} must expose (font-get font :otf)"
        );
        assert_eq!(
            font_match_p(&mut eval, &[arab_spec, font]).unwrap(),
            Value::T,
            "{backend:?} must match satisfied :otf spec"
        );
    }
}

#[test]
fn font_put_allows_extra_properties_on_font_object_and_entity() {
    use neomacs_display_protocol::font::{FontBackendKind, ResolvedFontIdentity};
    use neovm_value::tagged::header::{FontObjectData, FontObjectMetrics};
    use std::num::NonZeroU32;

    crate::test_utils::init_test_tracing();
    let fields = vec![
        Value::keyword("font-object"),
        Value::keyword("family"),
        Value::symbol("TestFamily"),
        Value::keyword("name"),
        Value::string("-Test-TestFamily-regular-normal-normal-*-14-*-*-*-p-0-iso10646-1"),
        Value::keyword("full-name"),
        Value::string("TestFamily:pixelsize=14"),
        Value::keyword("file"),
        Value::string("/tmp/test-extra.ttf"),
        Value::keyword("size"),
        Value::fixnum(14),
    ];
    let identity = ResolvedFontIdentity::from_platform_file_with_variations(
        FontBackendKind::Fontconfig,
        "/tmp/test-extra.ttf",
        0,
        None,
        Vec::new(),
    );
    let font_obj = Value::make_font(FontObjectData::new(
        fields.into(),
        FontObjectMetrics {
            pixel_size: 14,
            height: 16,
            max_width: 8,
            ascent: 12,
            descent: 4,
            space_width: 8,
            average_width: 8,
        },
        NonZeroU32::new(14).unwrap(),
        None,
        identity,
    ));

    // GNU `src/font.c:4358-4392` + `lisp/language/hebrew.el:138`:
    // non-spec properties (such as `'hebrew-precomposed`, `:my-custom`,
    // `:file`, `:combining-capability`) may be stored on font-objects and
    // font-entities via `font-put` and read back via `font-get`.
    let precomposed = Value::cons(Value::T, Value::cons(Value::fixnum(1), Value::fixnum(2)));
    assert_eq!(
        font_put(&[font_obj, Value::symbol("hebrew-precomposed"), precomposed]).unwrap(),
        precomposed,
        "font-put on font-object must store and return custom extra property"
    );
    assert_eq!(
        font_get(&[font_obj, Value::symbol("hebrew-precomposed")]).unwrap(),
        precomposed,
        "font-get on font-object must return custom extra property stored by font-put"
    );
    assert_eq!(
        font_put(&[
            font_obj,
            Value::symbol("hebrew-precomposed"),
            Value::symbol("updated")
        ])
        .unwrap(),
        Value::symbol("updated"),
        "font-put must overwrite existing custom extra property in place"
    );
    assert_eq!(
        font_get(&[font_obj, Value::symbol("hebrew-precomposed")]).unwrap(),
        Value::symbol("updated")
    );
    assert_eq!(
        font_put(&[font_obj, Value::keyword("my-custom"), Value::fixnum(42)]).unwrap(),
        Value::fixnum(42)
    );
    assert_eq!(
        font_get(&[font_obj, Value::keyword("my-custom")]).unwrap(),
        Value::fixnum(42)
    );

    // GNU `Ffont_get` (`src/font.c:4253-4254`) consults `FONT_EXTRA_INDEX`
    // before falling back to object-only slots or dynamic driver hooks,
    // including when the stored value is `nil`.
    assert_eq!(
        font_get(&[font_obj, Value::keyword("file")]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        font_put(&[
            font_obj,
            Value::keyword("file"),
            Value::string("custom-file")
        ])
        .unwrap(),
        Value::string("custom-file")
    );
    assert_eq!(
        font_get(&[font_obj, Value::keyword("file")]).unwrap(),
        Value::string("custom-file")
    );
    assert_eq!(
        font_get(&[font_obj, Value::keyword("combining-capability")]).unwrap(),
        Value::T
    );
    assert_eq!(
        font_put(&[font_obj, Value::keyword("combining-capability"), Value::NIL]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        font_get(&[font_obj, Value::keyword("combining-capability")]).unwrap(),
        Value::NIL,
        "explicit nil stored in extra alist must shadow dynamic driver hook"
    );

    // Built-in font-spec properties must still signal wrong-type-argument font-spec
    // on font-objects and font-entities (GNU `src/font.c:4374-4386`).
    let mut entity_slots = [Value::NIL; neovm_value::display_vocab::FontEntitySlot::COUNT];
    entity_slots[neovm_value::display_vocab::FontEntitySlot::Family.index()] =
        Value::symbol("TestFamily");
    let entity = Value::make_font_entity(neovm_value::tagged::header::FontEntityData::new(
        entity_slots,
        neovm_value::tagged::header::FontEntityInternal::default(),
    ));
    assert_eq!(
        font_put(&[entity, Value::symbol("my-prop"), Value::fixnum(99)]).unwrap(),
        Value::fixnum(99),
        "font-put on font-entity must allow custom extra properties"
    );
    assert_eq!(
        font_get(&[entity, Value::symbol("my-prop")]).unwrap(),
        Value::fixnum(99)
    );
    assert_eq!(
        font_get(&[entity, Value::keyword("my-prop")]).unwrap(),
        Value::NIL,
        "plain symbol extra 'my-prop must not alias keyword :my-prop"
    );
    assert_eq!(
        font_put(&[entity, Value::symbol("family"), Value::fixnum(7)]).unwrap(),
        Value::fixnum(7),
        "plain symbol 'family is not :family and must store verbatim without spec validation"
    );
    assert_eq!(
        font_get(&[entity, Value::symbol("family")]).unwrap(),
        Value::fixnum(7)
    );
    assert_eq!(
        font_get(&[entity, Value::keyword("family")]).unwrap(),
        Value::symbol("TestFamily"),
        "plain symbol 'family on font-entity must not alias :family"
    );

    // Plain-symbol extra `'family` on an empty font-spec must stay distinct
    // from built-in keyword `:family` in both directions.
    let empty_spec = font_spec(&[]).unwrap();
    assert_eq!(
        font_put(&[empty_spec, Value::symbol("family"), Value::fixnum(7)]).unwrap(),
        Value::fixnum(7)
    );
    assert_eq!(
        font_get(&[empty_spec, Value::symbol("family")]).unwrap(),
        Value::fixnum(7)
    );
    assert_eq!(
        font_get(&[empty_spec, Value::keyword("family")]).unwrap(),
        Value::NIL,
        "plain symbol 'family on font-spec must not leak into (font-get spec :family)"
    );

    for reserved in [
        "type", "foundry", "family", "adstyle", "registry", "weight", "slant", "width", "size",
        "dpi", "spacing", "avgwidth", "name", "script", "lang", "otf",
    ] {
        for target in [font_obj, entity] {
            let err = font_put(&[target, Value::keyword(reserved), Value::NIL])
                .expect_err("reserved font-spec property must reject non-font-spec targets");
            let neovm_value::error::FlowRef::Signal(sig) = err.kind() else {
                panic!("expected wrong-type-argument font-spec, got {err:?}");
            };
            assert_eq!(sig.symbol, intern("wrong-type-argument"));
            assert_eq!(sig.data.first(), Some(&Value::symbol("font-spec")));
        }
    }

    // Non-font targets check property kind first: reserved -> font-spec, custom -> font.
    let err_custom = font_put(&[
        Value::symbol("not-a-font"),
        Value::symbol("my-prop"),
        Value::fixnum(1),
    ])
    .expect_err("non-font must fail with wrong-type-argument font for custom prop");
    let neovm_value::error::FlowRef::Signal(sig) = err_custom.kind() else {
        panic!("expected wrong-type-argument font, got {err_custom:?}");
    };
    assert_eq!(sig.symbol, intern("wrong-type-argument"));
    assert_eq!(sig.data.first(), Some(&Value::symbol("font")));

    let err_reserved = font_put(&[
        Value::symbol("not-a-font"),
        Value::keyword("family"),
        Value::symbol("foo"),
    ])
    .expect_err("non-font must fail with wrong-type-argument font-spec for reserved prop");
    let neovm_value::error::FlowRef::Signal(sig) = err_reserved.kind() else {
        panic!("expected wrong-type-argument font-spec, got {err_reserved:?}");
    };
    assert_eq!(sig.symbol, intern("wrong-type-argument"));
    assert_eq!(sig.data.first(), Some(&Value::symbol("font-spec")));
}

#[test]
fn find_font_named_langsys_request_neither_errors_nor_crashes() {
    crate::test_utils::init_test_tracing();
    // GNU Emacs 31.1 segfaults when find-font/list-fonts reaches
    // `hbotf_check_features` with a named LANGSYS (an out-of-bounds read at
    // src/ftfont.c:3054-3066), so the form is GNU-UNDEFINED with no parity
    // row. The contract is that the named language system is carried into
    // matching unchanged: a symbol stays a named langsys, while the
    // validator's non-symbol quirk can never `eq` a tag and makes the
    // requirement unmatchable. Neomacs must build that request without
    // crashing or signalling; the resolver then returns the matching font or
    // nil (covered by the layout-engine fixture test).
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let spec = font_spec(&[
        Value::keyword("otf"),
        Value::list(vec![
            Value::symbol("arab"),
            Value::symbol("URD "),
            Value::list(vec![Value::symbol("rtlm")]),
        ]),
    ])
    .unwrap();
    let request =
        font_spec_resolve_request(&mut eval, &spec, None).expect("named LANGSYS must not error");
    let otf = request.otf.expect("the requirement reaches the request");
    assert!(matches!(
        otf.langsys,
        neovm_eval::emacs_core::eval::data::fontset_state::StoredOtfLangsys::Named(ref tag)
            if tag == "URD "
    ));

    let quirk = font_spec(&[
        Value::keyword("otf"),
        Value::list(vec![
            Value::symbol("arab"),
            Value::string("URD "),
            Value::list(vec![Value::symbol("rtlm")]),
        ]),
    ])
    .unwrap();
    let request = font_spec_resolve_request(&mut eval, &quirk, None)
        .expect("the validator quirk must not error");
    assert!(matches!(
        request.otf.expect("requirement").langsys,
        neovm_eval::emacs_core::eval::data::fontset_state::StoredOtfLangsys::Unmatchable
    ));
}

fn named_entity(family: &str, weight: FontWeight, size: i64) -> Value {
    let entity = build_font_entity_for_spec_match(&ResolvedFontSpecMatch {
        coverage_handle: None,
        driver: None,
        family: LispString::from_utf8(family),
        foundry: None,
        registry: Some(LispString::from_utf8("iso10646-1")),
        file: None,
        weight: Some(weight),
        slant: Some(FontSlant::Normal),
        width: Some(FontWidth::Normal),
        spacing: None,
        postscript_name: None,
        size: None,
    });
    font_put_entity_field(entity, "size", Value::fixnum(size));
    entity
}

#[test]
fn font_match_p_scores_style_at_gnu_granularity_and_size_exactly() {
    crate::test_utils::init_test_tracing();
    let entity = named_entity("Hack", FontWeight::NORMAL, 16);
    // GNU font_score compares the style-table code (the stored value shifted
    // right by its alias bits); the same row matches, a different row rejects.
    let same = font_spec(&[
        Value::keyword("family"),
        Value::string("Hack"),
        Value::keyword("weight"),
        Value::symbol("regular"),
    ])
    .unwrap();
    assert_eq!(call_font_match_p(vec![same, entity]).unwrap(), Value::T);
    let different = font_spec(&[
        Value::keyword("family"),
        Value::string("Hack"),
        Value::keyword("weight"),
        Value::symbol("bold"),
    ])
    .unwrap();
    assert!(call_font_match_p(vec![different, entity]).unwrap().is_nil());

    // A positive entity size is scored exactly: any different pixel size is
    // a positive score, and a factor-of-two difference is rejected outright.
    for (size, expected) in [(16, true), (13, false), (40, false)] {
        let spec = font_spec(&[
            Value::keyword("family"),
            Value::string("Hack"),
            Value::keyword("size"),
            Value::fixnum(size),
        ])
        .unwrap();
        assert_eq!(
            call_font_match_p(vec![spec, entity]).unwrap(),
            if expected { Value::T } else { Value::NIL },
            "size {size}"
        );
    }
}

#[test]
fn font_match_p_lang_arm_uses_the_fonts_lang_extra() {
    crate::test_utils::init_test_tracing();
    let entity = named_entity("Hack", FontWeight::NORMAL, 0);
    let spec = |lang: Value| {
        font_spec(&[
            Value::keyword("family"),
            Value::string("Hack"),
            Value::keyword("lang"),
            lang,
        ])
        .unwrap()
    };
    // The entity has no :lang extra, so GNU's assq miss rejects the spec.
    assert!(
        call_font_match_p(vec![spec(Value::symbol("ja")), entity])
            .unwrap()
            .is_nil()
    );
    // GNU's single-symbol branch tests `memq (val, XCDR (val2))`, so the
    // font's stored language value must have the languages in its cdr.
    font_put_entity_field(
        entity,
        "lang",
        Value::list(vec![Value::NIL, Value::symbol("ja")]),
    );
    // A single spec symbol must be `memq` in the font's language cdr.
    assert_eq!(
        call_font_match_p(vec![spec(Value::symbol("ja")), entity]).unwrap(),
        Value::T
    );
    assert!(
        call_font_match_p(vec![spec(Value::symbol("en")), entity])
            .unwrap()
            .is_nil()
    );
    // GNU validates :lang with font_prop_validate_symbol, so a list is not a
    // valid font-spec value even though font_spec_match has a list arm for
    // internally built specs.
    assert!(
        font_spec(&[
            Value::keyword("lang"),
            Value::list(vec![Value::symbol("ja")])
        ])
        .is_err()
    );
}

#[derive(Default)]
struct RecordingFaceQueryHost {
    last_font_match_face: Rc<RefCell<Option<RuntimeFace>>>,
    last_frame_font_request: Rc<RefCell<Option<(RuntimeFace, FrameFontSize)>>>,
    last_spec_request: Rc<RefCell<Option<FontSpecResolveRequest>>>,
}

impl DisplayHost for RecordingFaceQueryHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_font_for_char(
        &mut self,
        request: FontResolveRequest,
    ) -> Result<Option<ResolvedFontMatch>, String> {
        *self.last_font_match_face.borrow_mut() = Some(request.face.clone());
        let family = request
            .face
            .family_runtime_string_owned()
            .unwrap_or_else(|| "Hack".to_string());
        let weight = request.face.weight.unwrap_or(FontWeight::NORMAL);
        let slant = request.face.slant.unwrap_or(FontSlant::Normal);
        let width = request.face.width.unwrap_or(FontWidth::Normal);
        let pixel_size = match request.face.height {
            Some(crate::face::FaceHeight::Absolute(h)) if h > 0 => {
                ((h as f64) / 10.0).round() as u32
            }
            _ => 14,
        };
        Ok(Some(ResolvedFontMatch {
            font: neovm_eval::emacs_core::eval::test_resolved_opened_font(
                &family,
                Some("SRC"),
                Some("/fonts/Hack.ttf"),
                weight,
                slant,
                width,
                Some(&family),
                FontPxProbeResult {
                    pixel_size,
                    height: (pixel_size + 3) as i32,
                    ascent: pixel_size.saturating_sub(1) as i32,
                    descent: 4,
                    max_width: 8,
                    space_width: 8,
                    average_width: 8,
                },
                None,
            ),
            glyph_code: Some(65),
        }))
    }

    fn resolve_frame_font(
        &mut self,
        _frame_id: FrameId,
        _device_scale: neomacs_display_protocol::geometry::DeviceScale,
        request: FrameFontRequest,
    ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, String> {
        *self.last_frame_font_request.borrow_mut() = Some((request.face().clone(), request.size()));
        let family = request
            .face()
            .family_runtime_string_owned()
            .unwrap_or_else(|| "Hack".to_string());
        let weight = request.face().weight.unwrap_or(FontWeight::NORMAL);
        let slant = request.face().slant.unwrap_or(FontSlant::Normal);
        let width = request.face().width.unwrap_or(FontWidth::Normal);
        let (pixel_size, height_tenths) = match request.size() {
            FrameFontSize::Points(pt) => {
                (pt.get().round() as u32, (pt.get() * 10.0).round() as i32)
            }
            FrameFontSize::Pixels(px) => (px.get(), (px.get() * 10) as i32),
            _ => (14, 140),
        };
        Ok(Some(neovm_eval::emacs_core::eval::ResolvedFrameFont {
            font: neovm_eval::emacs_core::eval::test_resolved_opened_font(
                &family,
                Some("SRC"),
                Some("/fonts/Hack.ttf"),
                weight,
                slant,
                width,
                Some(&family),
                FontPxProbeResult {
                    pixel_size,
                    height: (pixel_size + 3) as i32,
                    ascent: pixel_size.saturating_sub(1) as i32,
                    descent: 4,
                    max_width: 8,
                    space_width: 8,
                    average_width: 8,
                },
                None,
            ),
            height_tenths,
        }))
    }

    fn resolve_font_for_spec(
        &mut self,
        request: FontSpecResolveRequest,
    ) -> Result<Option<ResolvedFontSpecMatch>, String> {
        *self.last_spec_request.borrow_mut() = Some(request.clone());
        Ok(Some(ResolvedFontSpecMatch {
            coverage_handle: None,
            driver: Some(intern("ftcrhb")),
            family: LispString::from_utf8("Hack"),
            foundry: Some(LispString::from_utf8("SRC")),
            registry: Some(LispString::from_utf8("iso10646-1")),
            file: Some(LispString::from_utf8("/fonts/Hack.ttf")),
            weight: request.weight.or(Some(FontWeight::NORMAL)),
            slant: request.slant.or(Some(FontSlant::Normal)),
            width: request.width.or(Some(FontWidth::Normal)),
            spacing: None,
            postscript_name: None,
            size: None,
        }))
    }
}

#[test]
fn frame_face_view_six_query_sites_demand_equals_cached_and_zero_rebuilds() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);

    let last_font_match_face = Rc::new(RefCell::new(None));
    let last_frame_font_request = Rc::new(RefCell::new(None));
    let last_spec_request = Rc::new(RefCell::new(None));
    eval.set_display_host(Box::new(RecordingFaceQueryHost {
        last_font_match_face: last_font_match_face.clone(),
        last_frame_font_request: last_frame_font_request.clone(),
        last_spec_request: last_spec_request.clone(),
    }));

    // Seed default face and define inheritance / remapping / diamond DAG faces.
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("family"),
            Value::string("Hack"),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("height"),
            Value::fixnum(140),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    for name in ["rev-x", "rev-y", "rev-a", "rev-b", "rev-c", "rev-d"] {
        builtin_internal_set_lisp_face_attribute(
            &mut eval,
            &[
                Value::symbol(name),
                Value::keyword("slant"),
                Value::symbol("normal"),
                Value::make_frame(frame_id.0),
            ],
        )
        .unwrap();
    }
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("rev-y"),
            Value::keyword("inherit"),
            Value::symbol("rev-x"),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();

    // Configure buffer text with `rev-y` (inherits remapped `rev-x`) and diamond `rev-a`.
    {
        let buf = eval.edit.buffers.current_buffer_mut().unwrap();
        buf.insert("abcd");
        let r01 = neovm_edit::buffer::EmacsByteRange::from_usize(0, 1);
        let r12 = neovm_edit::buffer::EmacsByteRange::from_usize(1, 2);
        let r23 = neovm_edit::buffer::EmacsByteRange::from_usize(2, 3);
        buf.text_props_put_property_in_emacs_byte_range(
            r01,
            Value::symbol("face"),
            Value::symbol("rev-y"),
        );
        buf.text_props_put_property_in_emacs_byte_range(
            r12,
            Value::symbol("face"),
            Value::symbol("rev-a"),
        );
        // Nested list + inline plist with :inherit
        buf.text_props_put_property_in_emacs_byte_range(
            r23,
            Value::symbol("face"),
            Value::list(vec![
                Value::list(vec![
                    Value::keyword("slant"),
                    Value::symbol("italic"),
                    Value::keyword("inherit"),
                    Value::symbol("rev-y"),
                ]),
                Value::symbol("default"),
            ]),
        );
    }

    // Set face-remapping-alist with self-remapping default, remapped parent rev-x,
    // and diamond DAG rev-a -> (rev-b rev-c) -> rev-d -> (:weight bold).
    let remap_alist = Value::list(vec![
        Value::list(vec![
            Value::symbol("default"),
            Value::list(vec![Value::keyword("height"), Value::make_float(2.0)]),
            Value::symbol("default"),
        ]),
        Value::list(vec![
            Value::symbol("rev-x"),
            Value::list(vec![Value::keyword("weight"), Value::symbol("bold")]),
            Value::symbol("rev-x"),
        ]),
        Value::list(vec![
            Value::symbol("rev-a"),
            Value::symbol("rev-b"),
            Value::symbol("rev-c"),
        ]),
        Value::list(vec![Value::symbol("rev-b"), Value::symbol("rev-d")]),
        Value::list(vec![Value::symbol("rev-c"), Value::symbol("rev-d")]),
        Value::list(vec![
            Value::symbol("rev-d"),
            Value::list(vec![Value::keyword("weight"), Value::symbol("bold")]),
        ]),
    ]);
    eval.set_variable("face-remapping-alist", remap_alist);

    let prop_str = Value::string("xy");
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(0),
        Value::fixnum(1),
        Value::symbol("face"),
        Value::symbol("rev-y"),
        prop_str,
    )
    .unwrap();

    let run_all_six = |eval: &mut Context| {
        crate::emacs_core::xfaces::reset_frame_lisp_face_table_rebuilds();

        // Site 1: font-at (buffer: inherited remapped parent, diamond DAG, nested plist :inherit)
        let _ = font_at(eval, &[Value::fixnum(1)]).unwrap();
        let f_buf_inherit = last_font_match_face.borrow().clone().unwrap();
        let _ = font_at(eval, &[Value::fixnum(2)]).unwrap();
        let f_buf_diamond = last_font_match_face.borrow().clone().unwrap();
        let _ = font_at(eval, &[Value::fixnum(3)]).unwrap();
        let f_buf_nested = last_font_match_face.borrow().clone().unwrap();

        // Site 2: font-at (string)
        let _ = font_at(eval, &[Value::fixnum(0), Value::NIL, prop_str]).unwrap();
        let f_str = last_font_match_face.borrow().clone().unwrap();

        // Site 3: face-font (default remapped, rev-y inherited remapped parent, diamond rev-a)
        let ff_def = crate::emacs_core::xfaces::builtin_face_font(
            eval,
            &[Value::symbol("default"), Value::make_frame(frame_id.0)],
        )
        .unwrap();
        let f_ff_def = last_font_match_face.borrow().clone().unwrap();
        let ff_y = crate::emacs_core::xfaces::builtin_face_font(
            eval,
            &[Value::symbol("rev-y"), Value::make_frame(frame_id.0)],
        )
        .unwrap();
        let f_ff_y = last_font_match_face.borrow().clone().unwrap();
        let ff_a = crate::emacs_core::xfaces::builtin_face_font(
            eval,
            &[Value::symbol("rev-a"), Value::make_frame(frame_id.0)],
        )
        .unwrap();
        let f_ff_a = last_font_match_face.borrow().clone().unwrap();

        // Site 4: x-list-fonts with FACE arg
        let _ = crate::emacs_core::display::builtin_x_list_fonts(
            eval,
            &[
                Value::string("*"),
                Value::symbol("rev-y"),
                Value::make_frame(frame_id.0),
            ],
        )
        .unwrap();
        let f_xlist = last_frame_font_request.borrow().clone().unwrap();

        // Site 5: resolve_current_buffer_remapped_default_face_font (window-body-width remap)
        let _ = resolve_current_buffer_remapped_default_face_font(eval, frame_id);
        let f_remap_def = last_frame_font_request.borrow().clone().unwrap();

        // Site 6: font-info with font-spec
        let spec = font_spec(&[Value::keyword("family"), Value::string("Hack")]).unwrap();
        let _ = font_info(eval, &[spec, Value::make_frame(frame_id.0)]).unwrap();
        let spec_req = last_spec_request.borrow().clone().unwrap();

        assert_eq!(
            crate::emacs_core::xfaces::frame_lisp_face_table_rebuilds(),
            0,
            "none of the 6 query sites may rebuild the full frame face table"
        );

        (
            f_buf_inherit,
            f_buf_diamond,
            f_buf_nested,
            f_str,
            ff_def,
            f_ff_def,
            ff_y,
            f_ff_y,
            ff_a,
            f_ff_a,
            f_xlist,
            f_remap_def,
            (spec_req.weight, spec_req.slant, spec_req.width),
        )
    };

    // Cold/Demand pass (before redisplay warms the frame cache)
    assert!(
        !crate::emacs_core::xfaces::FrameFaceView::new(&eval, frame_id, false).is_cached(),
        "frame cache should be cold before realization"
    );
    let demand = run_all_six(&mut eval);

    // Verify GNU semantics on Demand results:
    // - font-at starts from REMAPPED default (height 280) + rev-y -> bold
    assert_eq!(demand.0.weight, Some(FontWeight::BOLD));
    assert_eq!(
        demand.0.height,
        Some(crate::face::FaceHeight::Absolute(280))
    );
    // - diamond DAG rev-a -> bold + remapped default height 280
    assert_eq!(demand.1.weight, Some(FontWeight::BOLD));
    assert_eq!(
        demand.1.height,
        Some(crate::face::FaceHeight::Absolute(280))
    );
    // - nested inline plist with :inherit rev-y -> bold + italic + height 280
    assert_eq!(demand.2.weight, Some(FontWeight::BOLD));
    assert_eq!(demand.2.slant, Some(FontSlant::Italic));
    // - string font-at -> bold + height 280
    assert_eq!(demand.3.weight, Some(FontWeight::BOLD));
    assert_eq!(
        demand.3.height,
        Some(crate::face::FaceHeight::Absolute(280))
    );
    // - face-font 'default -> remapped default height 280
    assert_eq!(
        demand.5.height,
        Some(crate::face::FaceHeight::Absolute(280))
    );
    // - face-font 'rev-y / 'rev-a -> starts from UNREMAPPED default (height 140), bold!
    assert_eq!(demand.7.weight, Some(FontWeight::BOLD));
    assert_eq!(
        demand.7.height,
        Some(crate::face::FaceHeight::Absolute(140))
    );
    assert_eq!(demand.9.weight, Some(FontWeight::BOLD));
    assert_eq!(
        demand.9.height,
        Some(crate::face::FaceHeight::Absolute(140))
    );
    // - x-list-fonts 'rev-y -> bold, unremapped default height 140
    assert_eq!(demand.10.0.weight, Some(FontWeight::BOLD));
    assert_eq!(demand.10.1, FrameFontSize::points(14.0).unwrap());
    // - resolve_current_buffer_remapped_default_face_font -> height 280
    assert_eq!(demand.11.1, FrameFontSize::points(28.0).unwrap());

    // Warm the frame realization cache via sync_runtime_faces_for_frame, then run all 6 sites on Cached.
    eval.sync_runtime_faces_for_frame(frame_id);
    assert!(
        crate::emacs_core::xfaces::FrameFaceView::new(&eval, frame_id, false).is_cached(),
        "frame cache should be warm after realization"
    );
    let cached = run_all_six(&mut eval);

    // Invalidate the warm cache via an unrelated face mutation so production
    // `FrameFaceView::new` runs the Demand path on the exact same realized
    // frame state, and assert bit-for-bit `Demand == Cached` across all 6 sites!
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("unrelated-invalidation-face"),
            Value::keyword("underline"),
            Value::T,
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    assert!(
        !crate::emacs_core::xfaces::FrameFaceView::new(&eval, frame_id, false).is_cached(),
        "frame cache must be Demand after unrelated face edit"
    );
    let demand_after_realize = run_all_six(&mut eval);

    assert_eq!(
        demand_after_realize.0, cached.0,
        "Site 1 (font-at buffer inherit): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.1, cached.1,
        "Site 1 (font-at buffer diamond): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.2, cached.2,
        "Site 1 (font-at buffer nested): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.3, cached.3,
        "Site 2 (font-at string): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.4, cached.4,
        "Site 3 (face-font default return): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.5, cached.5,
        "Site 3 (face-font default face): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.6, cached.6,
        "Site 3 (face-font rev-y return): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.7, cached.7,
        "Site 3 (face-font rev-y face): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.8, cached.8,
        "Site 3 (face-font rev-a return): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.9, cached.9,
        "Site 3 (face-font rev-a face): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.10, cached.10,
        "Site 4 (x-list-fonts): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.11, cached.11,
        "Site 5 (remapped default): Demand != Cached"
    );
    assert_eq!(
        demand_after_realize.12, cached.12,
        "Site 6 (font-info): Demand != Cached"
    );

    // Re-warm cache and verify uninterned symbol with print name "bold" does not resolve in either mode.
    eval.sync_runtime_faces_for_frame(frame_id);
    let uninterned_bold = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("bold"));
    let empty_remap = FaceRemapping::new();
    let cached_uninterned = crate::emacs_core::xfaces::FrameFaceView::new(&eval, frame_id, false)
        .resolve_named_with_remapping(uninterned_bold, &empty_remap);
    let demand_uninterned =
        crate::emacs_core::xfaces::FrameFaceView::new_demand_for_test(&eval, frame_id, false)
            .resolve_named_with_remapping(uninterned_bold, &empty_remap);
    assert_eq!(cached_uninterned, demand_uninterned);
    assert_ne!(
        demand_uninterned.weight,
        Some(FontWeight::BOLD),
        "uninterned (make-symbol \"bold\") must not resolve interned `bold`"
    );
}

#[test]
fn set_face_font_after_weight_edit_invalidates_warm_frame_cache_and_clears_font_prop() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);

    let last_font_match_face = Rc::new(RefCell::new(None));
    eval.set_display_host(Box::new(RecordingFaceQueryHost {
        last_font_match_face: last_font_match_face.clone(),
        ..Default::default()
    }));

    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("family"),
            Value::string("Hack"),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("height"),
            Value::fixnum(140),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();

    // 1. Set rev-f's :font to a regular font-spec (resolved to opened font-object).
    let regular_spec = font_spec(&[
        Value::keyword("family"),
        Value::string("Hack"),
        Value::keyword("weight"),
        Value::symbol("normal"),
        Value::keyword("size"),
        Value::fixnum(14),
    ])
    .unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("rev-f"),
            Value::keyword("font"),
            regular_spec,
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    let stored_font_obj = crate::emacs_core::xfaces::builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("rev-f"),
            Value::keyword("font"),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    assert!(is_font_object(&stored_font_obj));

    // 2. Override :weight to bold: GNU `font_clear_prop` must replace the stored
    //    font-object with a font-spec whose :weight and :name are cleared.
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("rev-f"),
            Value::keyword("weight"),
            Value::symbol("bold"),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    let cleared_font = crate::emacs_core::xfaces::builtin_internal_get_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("rev-f"),
            Value::keyword("font"),
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    assert!(
        is_font_spec(&cleared_font),
        "setting :weight must convert stored font-object into a font-spec via font_clear_prop"
    );
    assert!(
        font_get(&[cleared_font, Value::keyword("weight")])
            .unwrap()
            .is_nil(),
        "font_clear_prop must clear :weight in the copied font-spec"
    );

    // 3. Warm the frame realization cache while rev-f is bold.
    eval.sync_runtime_faces_for_frame(frame_id);
    assert!(crate::emacs_core::xfaces::FrameFaceView::new(&eval, frame_id, false).is_cached());
    let _ = crate::emacs_core::xfaces::builtin_face_font(
        &mut eval,
        &[Value::symbol("rev-f"), Value::make_frame(frame_id.0)],
    )
    .unwrap();
    assert_eq!(
        last_font_match_face.borrow().as_ref().unwrap().weight,
        Some(FontWeight::BOLD)
    );

    // 4. Re-apply the original regular opened font-object via :font.
    //    This MUST invalidate the warm cache and revert rev-f's weight to normal!
    let gen_before = eval.face_change_count();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("rev-f"),
            Value::keyword("font"),
            stored_font_obj,
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    assert!(
        eval.face_change_count() > gen_before,
        "set-face-font changing derived :weight must bump face_change_count"
    );
    assert!(
        !crate::emacs_core::xfaces::FrameFaceView::new(&eval, frame_id, false).is_cached(),
        "set-face-font must invalidate the warm frame realization cache"
    );
    let _ = crate::emacs_core::xfaces::builtin_face_font(
        &mut eval,
        &[Value::symbol("rev-f"), Value::make_frame(frame_id.0)],
    )
    .unwrap();
    assert_eq!(
        last_font_match_face
            .borrow()
            .as_ref()
            .unwrap()
            .weight
            .map(FontWeight::css_weight),
        Some(FontWeight::NORMAL.css_weight()),
        "face-font immediately after set-face-font must see regular/normal weight (400), not stale bold"
    );
}

#[test]
fn multi_frame_face_view_uses_each_frames_own_default_and_warm_cache() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let f1 = ensure_selected_gui_frame(&mut eval);
    let current_buf_id = eval.edit.buffers.current_buffer_id().unwrap();
    let f2 = eval
        .frame_manager_mut()
        .create_frame("f2", 800, 600, current_buf_id);
    eval.frame_manager_mut()
        .get_mut(f2)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));

    let last_font_match_face = Rc::new(RefCell::new(None));
    eval.set_display_host(Box::new(RecordingFaceQueryHost {
        last_font_match_face: last_font_match_face.clone(),
        ..Default::default()
    }));

    // Distinct default heights on f1 (120) vs f2 (220), and f2-only custom face.
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("height"),
            Value::fixnum(120),
            Value::make_frame(f1.0),
        ],
    )
    .unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("height"),
            Value::fixnum(220),
            Value::make_frame(f2.0),
        ],
    )
    .unwrap();
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("f2-only"),
            Value::keyword("weight"),
            Value::symbol("bold"),
            Value::make_frame(f2.0),
        ],
    )
    .unwrap();

    // Before redisplay (Demand): f1 sees 120, f2 sees 220.
    let _ = crate::emacs_core::xfaces::builtin_face_font(
        &mut eval,
        &[Value::symbol("default"), Value::make_frame(f1.0)],
    )
    .unwrap();
    assert_eq!(
        last_font_match_face.borrow().as_ref().unwrap().height,
        Some(crate::face::FaceHeight::Absolute(120))
    );
    let _ = crate::emacs_core::xfaces::builtin_face_font(
        &mut eval,
        &[Value::symbol("default"), Value::make_frame(f2.0)],
    )
    .unwrap();
    assert_eq!(
        last_font_match_face.borrow().as_ref().unwrap().height,
        Some(crate::face::FaceHeight::Absolute(220))
    );

    // Sync f1, then sync f2 (so eval.face_table() now holds f2's snapshot).
    eval.sync_runtime_faces_for_frame(f1);
    eval.sync_runtime_faces_for_frame(f2);

    // f1 MUST still hit its own warm Cached table without rejecting on same_snapshot!
    assert!(
        crate::emacs_core::xfaces::FrameFaceView::new(&eval, f1, true).is_cached(),
        "f1 must stay Cached even after f2 redisplayed last"
    );
    let _ = crate::emacs_core::xfaces::builtin_face_font(
        &mut eval,
        &[Value::symbol("default"), Value::make_frame(f1.0)],
    )
    .unwrap();
    assert_eq!(
        last_font_match_face.borrow().as_ref().unwrap().height,
        Some(crate::face::FaceHeight::Absolute(120))
    );

    // Mutate f1's default height to 160 BEFORE redisplay -> f1 sees 160 immediately
    // on Demand, does NOT leak f2-only, and f2 remains warm at 220!
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::keyword("height"),
            Value::fixnum(160),
            Value::make_frame(f1.0),
        ],
    )
    .unwrap();
    assert!(
        !crate::emacs_core::xfaces::FrameFaceView::new(&eval, f1, true).is_cached(),
        "mutating f1 must invalidate f1"
    );
    assert!(
        crate::emacs_core::xfaces::FrameFaceView::new(&eval, f2, true).is_cached(),
        "mutating f1 must keep f2 cached"
    );
    let empty_remap = FaceRemapping::new();
    let f1_default = crate::emacs_core::xfaces::FrameFaceView::new(&eval, f1, true)
        .resolve_default(&empty_remap);
    assert_eq!(
        f1_default.height,
        Some(crate::face::FaceHeight::Absolute(160))
    );
    let f1_no_leak = crate::emacs_core::xfaces::FrameFaceView::new(&eval, f1, true)
        .resolve_named_with_remapping(Value::symbol("f2-only"), &empty_remap);
    assert_ne!(
        f1_no_leak.weight,
        Some(FontWeight::BOLD),
        "f1 Demand lookup must not leak f2-only from eval.face_table()"
    );
}

/// Lead note on class 1a: a quit (or any other hop terminal that is not a
/// catalog reply) during a worker's routed font-size request is the
/// caller's condition, as GNU delivers it; only a genuine host refusal (or
/// no host) keeps the direct body's pixel-size-1 fallback.
#[test]
fn font_size_query_propagates_quit_and_keeps_the_host_refusal_fallback() {
    use neovm_eval::emacs_core::eval::font_host::FontHostReply;
    let quit = super::opening_pixels_or_host_fallback(Err(neovm_value::error::signal(
        neovm_value::error::LispCondition::Quit,
        vec![],
    )));
    match quit {
        Err(flow) => assert!(
            format!("{flow:?}").contains("quit"),
            "the quit itself propagates: {flow:?}"
        ),
        Ok(pixels) => panic!("a quit became pixel size {pixels}"),
    }
    assert_eq!(
        super::opening_pixels_or_host_fallback(Ok(Some(FontHostReply::HostError(
            "no catalog".into()
        ))))
        .ok(),
        Some(1)
    );
    assert_eq!(
        super::opening_pixels_or_host_fallback(Ok(None)).ok(),
        Some(1)
    );
    assert_eq!(
        super::opening_pixels_or_host_fallback(Ok(Some(FontHostReply::PixelSize(None)))).ok(),
        Some(1)
    );
    assert_eq!(
        super::opening_pixels_or_host_fallback(Ok(Some(FontHostReply::PixelSize(Some(13))))).ok(),
        Some(13)
    );
}

#[test]
fn opened_font_objects_expose_backend_driver_type_without_altering_xlfd() {
    crate::test_utils::init_test_tracing();
    let _eval = Context::new(crate::test_utils::unit_runtime());
    let metrics = FontPxProbeResult {
        pixel_size: 13,
        height: 15,
        ascent: 12,
        descent: 3,
        max_width: 8,
        space_width: 8,
        average_width: 8,
    };

    for (backend, expected_type) in [
        (
            neomacs_display_protocol::font::FontBackendKind::Fontconfig,
            "ftcrhb",
        ),
        (
            neomacs_display_protocol::font::FontBackendKind::CoreText,
            "mac-ct",
        ),
        (
            neomacs_display_protocol::font::FontBackendKind::DirectWrite,
            "harfbuzz",
        ),
    ] {
        let mut opened = neovm_eval::emacs_core::eval::test_resolved_opened_font(
            "Courier New",
            None,
            None,
            FontWeight::NORMAL,
            FontSlant::Normal,
            FontWidth::Normal,
            Some("CourierNewPSMT"),
            metrics,
            None,
        );
        opened.resolved.identity =
            neomacs_display_protocol::font::ResolvedFontIdentity::from_memory(
                backend,
                format!("test:{expected_type}:CourierNew"),
                0,
                Some("CourierNewPSMT".to_owned()),
            );

        let face = RuntimeFace::new("default");
        let matched = ResolvedFontMatch {
            font: opened.clone(),
            glyph_code: Some(65),
        };
        let from_match = opened_font_from_resolved_match(&face, &matched);
        let from_open = font_object_from_opened(
            &opened,
            neovm_eval::emacs_core::eval::DriverPixelSize::opened_strike(13),
            13,
            Some(100),
        );
        let from_frame = build_frame_font_object_from_resolution(
            &face,
            &neovm_eval::emacs_core::eval::ResolvedFrameFont {
                font: opened,
                height_tenths: 100,
            },
            None,
        );

        for (font, expected_xlfd) in [
            (
                from_match,
                "-*-Courier New-regular-normal-normal-*-13-*-*-*-*-0-iso10646-1",
            ),
            (
                from_open,
                "-*-Courier New-regular-normal-normal-*-13-*-*-*-m-0-iso10646-1",
            ),
            (
                from_frame,
                "-*-Courier New-regular-normal-normal-*-13-*-*-*-*-0-iso10646-1",
            ),
        ] {
            assert_eq!(
                font_get(&[font, Value::keyword("type")]).unwrap(),
                Value::from_sym_id(intern(expected_type)),
                "opened font from {backend:?} must report :type {expected_type}"
            );
            let xlfd = font_xlfd_name(&[font]).unwrap();
            assert_eq!(
                xlfd.as_utf8_str(),
                Some(expected_xlfd),
                "XLFD must not prepend driver type for {backend:?}"
            );
        }
    }
}

#[test]
fn find_font_forwards_driver_type_and_exposes_entity_type() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let _frame_id = ensure_selected_gui_frame(&mut eval);

    let last_request = Rc::new(RefCell::new(None));
    let matched = ResolvedFontSpecMatch {
        coverage_handle: None,
        driver: Some(intern("mac-ct")),
        family: LispString::from_utf8("Menlo"),
        foundry: None,
        registry: Some(LispString::from_utf8("iso10646-1")),
        file: None,
        weight: Some(FontWeight::NORMAL),
        slant: Some(FontSlant::Normal),
        width: Some(FontWidth::Normal),
        spacing: Some(100),
        postscript_name: Some(LispString::from_utf8("Menlo-Regular")),
        size: None,
    };
    eval.set_display_host(Box::new(CapturingFindFontDisplayHost {
        last_request: last_request.clone(),
        matched: Some(matched),
    }));

    let spec = font_spec(&[
        Value::keyword("family"),
        Value::string("Menlo"),
        Value::keyword("type"),
        Value::symbol("mac-ct"),
    ])
    .unwrap();
    let entity = find_font(&mut eval, &[spec]).unwrap();
    assert_eq!(
        last_request.borrow().as_ref().and_then(|req| req.driver),
        Some(intern("mac-ct"))
    );
    assert_eq!(
        font_get(&[entity, Value::keyword("type")]).unwrap(),
        Value::from_sym_id(intern("mac-ct"))
    );

    let uninterned = neovm_value::intern::make_uninterned_symbol("mac-ct");
    let uninterned_spec = font_spec(&[
        Value::keyword("family"),
        Value::string("Menlo"),
        Value::keyword("type"),
        Value::from_sym_id(uninterned),
    ])
    .unwrap();
    let _ = find_font(&mut eval, &[uninterned_spec]).unwrap();
    assert_eq!(
        last_request.borrow().as_ref().and_then(|req| req.driver),
        Some(uninterned),
        "find-font must preserve uninterned :type symbol identity on the request"
    );

    // GNU `font_intern_prop` (src/font.c:586-595) interns string values for `:type`.
    let string_type_spec = font_spec(&[
        Value::keyword("family"),
        Value::string("Menlo"),
        Value::keyword("type"),
        Value::string("ftcrhb"),
    ])
    .unwrap();
    assert_eq!(
        font_get(&[string_type_spec, Value::keyword("type")]).unwrap(),
        Value::from_sym_id(intern("ftcrhb")),
        "string :type must be interned to a symbol"
    );
    let _ = find_font(&mut eval, &[string_type_spec]).unwrap();
    assert_eq!(
        last_request.borrow().as_ref().and_then(|req| req.driver),
        Some(intern("ftcrhb")),
        "find-font must forward interned string :type symbol"
    );
}

/// GNU w32font renders a size of zero or less at GDI's own height but keeps
/// the request as `font->pixel_size` (`src/w32font.c:1072-1142`):
/// `query-font` and the object name report it (`font_unparse_xlfd` writes
/// `*`), while glyph measurement keeps the strike that was rendered.
#[test]
fn an_object_whose_driver_reports_the_request_keeps_its_rendered_strike() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let metrics = FontPxProbeResult {
        pixel_size: 16,
        height: 19,
        ascent: 15,
        descent: 4,
        max_width: 9,
        space_width: 9,
        average_width: 9,
    };
    let opened = neovm_eval::emacs_core::eval::test_resolved_opened_font(
        "Consolas",
        None,
        None,
        FontWeight::NORMAL,
        FontSlant::Normal,
        FontWidth::Normal,
        Some("Consolas"),
        metrics,
        None,
    );
    let requested = neovm_eval::emacs_core::eval::NonPositivePixelSize::ZERO;
    let object = font_object_from_opened(
        &opened,
        neovm_eval::emacs_core::eval::DriverPixelSize::AsRequested(requested),
        0,
        Some(100),
    );
    let data = object.as_font_data().expect("opened font object");
    assert_eq!(data.metrics.pixel_size, 0, "query-font reports the request");
    assert_eq!(
        data.render_pixel_size.get(),
        16,
        "the rendered strike stays"
    );
    assert_eq!(
        font_get(&[object, Value::keyword("size")]).unwrap(),
        Value::fixnum(0)
    );
    let query = query_font(&mut eval, &[object]).expect("query-font");
    let query = query.as_vector_data().expect("query-font vector").clone();
    assert_eq!(query[2], Value::fixnum(0));
    let name = query[0].as_utf8_str().expect("object name").to_owned();
    assert!(
        name.contains("-normal-*-*-*-"),
        "the XLFD pixel and point fields are `*`: {name}"
    );
}

#[test]
fn face_font_and_named_font_info_caches_hit_and_invalidate_1181() {
    crate::test_utils::init_test_tracing();

    struct CountingFontQueryHost {
        char_resolve_calls: Rc<RefCell<usize>>,
        spec_resolve_calls: Rc<RefCell<usize>>,
        metrics_probe_calls: Rc<RefCell<usize>>,
    }

    impl DisplayHost for CountingFontQueryHost {
        fn realize_gui_frame(
            &mut self,
            _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(
            &mut self,
            _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
        ) -> Result<(), String> {
            Ok(())
        }

        fn resolve_font_for_char(
            &mut self,
            request: FontResolveRequest,
        ) -> Result<Option<ResolvedFontMatch>, String> {
            *self.char_resolve_calls.borrow_mut() += 1;
            let px = request
                .face
                .height
                .and_then(|h| match h {
                    FaceHeight::Absolute(tenths) => Some((tenths / 10).max(8) as u32),
                    FaceHeight::Relative(_) => None,
                })
                .unwrap_or(14);
            let px_i32 = px as i32;
            let metrics = FontPxProbeResult {
                pixel_size: px,
                height: px_i32 + 2,
                ascent: px_i32,
                descent: 2,
                max_width: (px_i32 / 2).max(1),
                space_width: (px_i32 / 2).max(1),
                average_width: (px_i32 / 2).max(1),
            };
            let font = neovm_eval::emacs_core::eval::test_resolved_opened_font(
                "CacheMono",
                Some("fixture"),
                Some("iso10646-1"),
                request.face.weight.unwrap_or(FontWeight::NORMAL),
                request.face.slant.unwrap_or(FontSlant::Normal),
                request.face.width.unwrap_or(FontWidth::Normal),
                Some("/fixture/cachemono.ttf"),
                metrics,
                None,
            );
            Ok(Some(ResolvedFontMatch {
                glyph_code: Some(65),
                font,
            }))
        }

        fn resolve_font_for_spec(
            &mut self,
            _request: FontSpecResolveRequest,
        ) -> Result<Option<ResolvedFontSpecMatch>, String> {
            *self.spec_resolve_calls.borrow_mut() += 1;
            Ok(Some(ResolvedFontSpecMatch {
                coverage_handle: None,
                driver: None,
                foundry: Some(LispString::from_utf8("fixture")),
                family: LispString::from_utf8("CacheMono"),
                registry: Some(LispString::from_utf8("iso10646-1")),
                file: Some(LispString::from_utf8("/fixture/cachemono.ttf")),
                weight: Some(FontWeight::NORMAL),
                slant: Some(FontSlant::Normal),
                width: Some(FontWidth::Normal),
                postscript_name: None,
                spacing: Some(100),
                size: None,
            }))
        }

        fn probe_font_entity_metrics(
            &mut self,
            request: FontEntityMetricsRequest,
        ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFontEntityMetrics>, String>
        {
            *self.metrics_probe_calls.borrow_mut() += 1;
            let px = match request.size {
                FontOpeningSize::Pixels(px) => px.get(),
                FontOpeningSize::NamedDefault {
                    frame_fontsize: Some(points),
                } => points.get().round().max(1.0) as u32,
                _ => 14,
            };
            let px_i32 = px as i32;
            Ok(Some(
                neovm_eval::emacs_core::eval::ResolvedFontEntityMetrics {
                    driver_pixel_size: neovm_eval::emacs_core::eval::DriverPixelSize::opened_strike(
                        px,
                    ),
                    metrics: FontPxProbeResult {
                        pixel_size: px,
                        height: px_i32 + 2,
                        ascent: px_i32,
                        descent: 2,
                        max_width: (px_i32 / 2).max(1),
                        space_width: (px_i32 / 2).max(1),
                        average_width: (px_i32 / 2).max(1),
                    },
                    file: Some(LispString::from_utf8("/fixture/cachemono.ttf")),
                    capability: Some(std::sync::Arc::new(FontOtfCapability {
                        gsub: vec![("latn".into(), vec![(None, vec!["liga".into()])])],
                        gpos: Vec::new(),
                    })),
                },
            ))
        }
    }

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let fid = ensure_selected_gui_frame(&mut eval);
    if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
        frame.set_parameter(Value::symbol("fontsize"), Value::fixnum(14));
    }
    let char_calls = Rc::new(RefCell::new(0usize));
    let spec_calls = Rc::new(RefCell::new(0usize));
    let probe_calls = Rc::new(RefCell::new(0usize));
    eval.set_display_host(Box::new(CountingFontQueryHost {
        char_resolve_calls: Rc::clone(&char_calls),
        spec_resolve_calls: Rc::clone(&spec_calls),
        metrics_probe_calls: Rc::clone(&probe_calls),
    }));

    // 1. Repeated `(face-font 'default)` hits the per-frame O(1) cache.
    let ff1 = crate::emacs_core::xfaces::builtin_face_font(&mut eval, &[Value::symbol("default")])
        .expect("face-font #1");
    let ff2 = crate::emacs_core::xfaces::builtin_face_font(&mut eval, &[Value::symbol("default")])
        .expect("face-font #2");
    assert_eq!(ff1, ff2);
    assert_eq!(
        *char_calls.borrow(),
        1,
        "steady-state (face-font 'default) must hit frame cache without calling DisplayHost"
    );

    // 2. Repeated `(font-info NAME)` hits the per-frame O(1) cache and
    //    materializes fresh vector, string, and capability cons trees on every
    //    hit so mutating any of them never corrupts cached state.
    let fi1 = font_info(&mut eval, &[Value::string("CacheMono")]).expect("font-info #1");
    let fi2 = font_info(&mut eval, &[Value::string("CacheMono")]).expect("font-info #2");
    assert_eq!(
        fi1.as_vector_data().unwrap().at(0),
        fi2.as_vector_data().unwrap().at(0)
    );
    assert_eq!(*spec_calls.borrow(), 1);
    assert_eq!(*probe_calls.borrow(), 1);
    let orig_name = fi1
        .as_vector_data()
        .unwrap()
        .at(0)
        .as_utf8_str()
        .expect("slot 0 font name")
        .to_owned();
    let cap1 = fi1.as_vector_data().unwrap().at(13);
    assert!(cap1.is_cons());
    assert_eq!(cap1.cons_car(), Value::symbol("opentype"));
    // Mutate vector slot 0, mutate slot 0 string in place, and mutate slot 13
    // capability cons tree (`setcar`) on the returned value.
    let slot0_str = fi1.as_vector_data().unwrap().at(0);
    assert!(slot0_str.set_string_byte_same_char_count(0, b'X'));
    cap1.set_car(Value::symbol("neomacs-mutated-cap"));
    fi1.set_vector_slot(0, Value::string("MUTATED"));
    let fi3 = font_info(&mut eval, &[Value::string("CacheMono")]).expect("font-info #3");
    assert_eq!(
        fi3.as_vector_data().unwrap().at(0).as_utf8_str(),
        Some(orig_name.as_str()),
        "cached (font-info NAME) must isolate both vector slot and string mutations"
    );
    let cap3 = fi3.as_vector_data().unwrap().at(13);
    assert!(cap3.is_cons());
    assert_eq!(
        cap3.cons_car(),
        Value::symbol("opentype"),
        "cached (font-info NAME) must materialize a fresh capability cons tree"
    );
    assert_eq!(*probe_calls.borrow(), 1);

    // 2b. Opened font objects also materialize fresh capability cons trees on
    //     `font-info`, `query-font`, and `(font-get FONT :otf)`.
    let opened = opened_font_with_capability(FontOtfCapability {
        gsub: vec![("latn".into(), vec![(None, vec!["liga".into()])])],
        gpos: Vec::new(),
    });
    let obj_info1 = font_info(&mut eval, &[opened]).expect("font-info font-object #1");
    let obj_cap1 = obj_info1.as_vector_data().unwrap().at(13);
    assert_eq!(obj_cap1.cons_car(), Value::symbol("opentype"));
    obj_cap1.set_car(Value::symbol("mutated-font-obj-cap"));
    let obj_info2 = font_info(&mut eval, &[opened]).expect("font-info font-object #2");
    assert_eq!(
        obj_info2.as_vector_data().unwrap().at(13).cons_car(),
        Value::symbol("opentype"),
        "(font-info FONT-OBJECT) must return a fresh capability cons tree"
    );
    let q1 = query_font(&mut eval, &[opened]).expect("query-font #1");
    let q1_cap = q1.as_vector_data().unwrap().at(8);
    assert_eq!(q1_cap.cons_car(), Value::symbol("opentype"));
    q1_cap.set_car(Value::symbol("mutated-query-cap"));
    let q2 = query_font(&mut eval, &[opened]).expect("query-font #2");
    assert_eq!(
        q2.as_vector_data().unwrap().at(8).cons_car(),
        Value::symbol("opentype"),
        "(query-font FONT-OBJECT) must return a fresh capability cons tree"
    );
    let otf1 = font_get(&[opened, Value::keyword("otf")]).expect("font-get :otf #1");
    assert!(otf1.is_cons());
    otf1.set_car(Value::symbol("mutated-otf-pair"));
    let otf2 = font_get(&[opened, Value::keyword("otf")]).expect("font-get :otf #2");
    assert!(otf2.cons_car().is_cons());
    assert_eq!(
        otf2.cons_car().cons_car().cons_car(),
        Value::symbol("latn"),
        "(font-get FONT-OBJECT :otf) must return a fresh capability cons tree"
    );

    // 3. A `face-font-rescale-alist` capture reuses the offered Arc on steady
    //    state and refuses it immediately on in-place `setcdr` mutation (as
    //    well as invalidating FrameFontQueryCache).
    eval.eval_str("(setq face-font-rescale-alist '((\"-cdac$\" . 1.3)))")
        .expect("set rescale alist");
    let r1 = neovm_eval::emacs_core::eval::data::font_rescale::capture_face_font_rescale_rules_arc(
        &eval, None,
    );
    let r2 = neovm_eval::emacs_core::eval::data::font_rescale::capture_face_font_rescale_rules_arc(
        &eval,
        Some(&r1),
    );
    assert!(
        std::sync::Arc::ptr_eq(&r1, &r2),
        "unchanged string-pattern face-font-rescale-alist must reuse the offered Arc"
    );
    let unoffered =
        neovm_eval::emacs_core::eval::data::font_rescale::capture_face_font_rescale_rules_arc(
            &eval, None,
        );
    assert!(
        !std::sync::Arc::ptr_eq(&r1, &unoffered),
        "a capture with nothing offered must not reuse ambient per-thread state"
    );
    assert_eq!(*r1, *unoffered);
    let _ = crate::emacs_core::xfaces::builtin_face_font(&mut eval, &[Value::symbol("default")])
        .expect("face-font under rescale");
    let calls_before_mutate = *char_calls.borrow();
    eval.eval_str("(setcdr (car face-font-rescale-alist) 1.5)")
        .expect("in-place setcdr");
    let r3 = neovm_eval::emacs_core::eval::data::font_rescale::capture_face_font_rescale_rules_arc(
        &eval,
        Some(&r2),
    );
    assert!(
        !std::sync::Arc::ptr_eq(&r2, &r3),
        "in-place setcdr on face-font-rescale-alist must invalidate the cached Arc"
    );
    assert_eq!(r3.rules()[0].ratio, 1.5);
    let _ = crate::emacs_core::xfaces::builtin_face_font(&mut eval, &[Value::symbol("default")])
        .expect("face-font after rescale setcdr");
    assert_eq!(
        *char_calls.borrow(),
        calls_before_mutate + 1,
        "in-place rescale mutation must rotate FrameFontQueryStamp"
    );

    // 4. Changing frame `fontsize` invalidates `(font-info NAME)` cache.
    if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
        frame.set_parameter(Value::symbol("fontsize"), Value::fixnum(20));
    }
    let fi_resized =
        font_info(&mut eval, &[Value::string("CacheMono")]).expect("font-info after fontsize");
    assert_eq!(
        fi_resized.as_vector_data().unwrap().at(2),
        Value::fixnum(20)
    );
    assert_eq!(*probe_calls.borrow(), 2);

    // 5. `(clear-font-cache)` invalidates both `face-font` and `font-info(NAME)` caches.
    let char_before_clear = *char_calls.borrow();
    let probe_before_clear = *probe_calls.borrow();
    assert!(clear_font_cache(&mut eval, &[]).unwrap().is_nil());
    let _ = crate::emacs_core::xfaces::builtin_face_font(&mut eval, &[Value::symbol("default")])
        .expect("face-font after clear");
    let _ = font_info(&mut eval, &[Value::string("CacheMono")]).expect("font-info after clear");
    assert_eq!(*char_calls.borrow(), char_before_clear + 1);
    assert_eq!(*probe_calls.borrow(), probe_before_clear + 1);

    // 6. In-place `setcar` on `current-iso639-language` cons list invalidates
    //    `FrameFontQueryStamp` even when the cons pointer address is unchanged.
    eval.eval_str("(setq current-iso639-language (list 'ja))")
        .expect("set current-iso639-language");
    let _ = crate::emacs_core::xfaces::builtin_face_font(&mut eval, &[Value::symbol("default")])
        .expect("face-font with ja");
    let calls_before_lang_mutate = *char_calls.borrow();
    eval.eval_str("(setcar current-iso639-language 'en)")
        .expect("mutate current-iso639-language");
    let _ = crate::emacs_core::xfaces::builtin_face_font(&mut eval, &[Value::symbol("default")])
        .expect("face-font after lang setcar");
    assert_eq!(
        *char_calls.borrow(),
        calls_before_lang_mutate + 1,
        "in-place setcar on current-iso639-language must invalidate face-font cache"
    );

    // 7. Buffer-local `face-font-rescale-alist` is observed across buffer switches.
    let buf_a = eval.edit.buffers.create_buffer("rescale-buf-a");
    let buf_b = eval.edit.buffers.create_buffer("rescale-buf-b");
    eval.edit.buffers.set_current(buf_a);
    eval.eval_str("(set (make-local-variable 'face-font-rescale-alist) '((\"CacheMono\" . 2.0)))")
        .expect("set local rescale in buf A");
    let ra = neovm_eval::emacs_core::eval::data::font_rescale::capture_face_font_rescale_rules_arc(
        &eval, None,
    );
    assert_eq!(ra.rules().len(), 1);
    assert_eq!(ra.rules()[0].ratio, 2.0);
    eval.edit.buffers.set_current(buf_b);
    let rb = neovm_eval::emacs_core::eval::data::font_rescale::capture_face_font_rescale_rules_arc(
        &eval, None,
    );
    assert_eq!(rb.rules()[0].ratio, 1.5);
    eval.edit.buffers.set_current(buf_a);
    let ra2 = neovm_eval::emacs_core::eval::data::font_rescale::capture_face_font_rescale_rules_arc(
        &eval, None,
    );
    assert_eq!(ra2.rules()[0].ratio, 2.0);
}

#[test]
fn font_at_reuses_cached_eq_font_object_across_calls() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "JetBrains Mono",
            None,
            Some("JetBrainsMono-Regular"),
            Some(17),
            FontPxProbeResult {
                pixel_size: 14,
                height: 17,
                ascent: 13,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        match_char: Some(u32::from(' ')),
        ..Default::default()
    }));

    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer for font-at eq cache test")
        .insert("   ");

    let probe = Value::string(" ");
    let str_first = font_at(&mut eval, &[Value::fixnum(0), Value::NIL, probe]).unwrap();
    let str_second = font_at(&mut eval, &[Value::fixnum(0), Value::NIL, probe]).unwrap();
    assert!(
        fontp(&[str_first, Value::symbol("font-object")])
            .unwrap()
            .is_truthy()
    );
    assert_eq!(
        str_first, str_second,
        "repeated string font-at must return an eq cached font-object"
    );

    let buf_first = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();
    let buf_second = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();
    assert_eq!(
        buf_first, buf_second,
        "repeated buffer font-at must return an eq cached font-object"
    );
    assert_eq!(
        buf_first, str_first,
        "buffer and string font-at resolving the same opened font on the same frame must be eq"
    );

    // Distinct face `:height` values that resolve to the same opened strike
    // must keep their own `:height` property instead of exposing the earlier
    // face's height.
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer for distinct height test");
        let face_h120 = Value::list(vec![Value::symbol(":height"), Value::fixnum(120)]);
        let face_h124 = Value::list(vec![Value::symbol(":height"), Value::fixnum(124)]);
        buffer.text_props_put_property_in_emacs_byte_range(
            neovm_edit::buffer::EmacsByteRange::from_usize(1, 2),
            Value::symbol("face"),
            face_h120,
        );
        buffer.text_props_put_property_in_emacs_byte_range(
            neovm_edit::buffer::EmacsByteRange::from_usize(2, 3),
            Value::symbol("face"),
            face_h124,
        );
    }
    let font_h120 = font_at(&mut eval, &[Value::fixnum(2)]).unwrap();
    let font_h124 = font_at(&mut eval, &[Value::fixnum(3)]).unwrap();
    let font_h120_again = font_at(&mut eval, &[Value::fixnum(2)]).unwrap();
    assert_eq!(
        font_h120, font_h120_again,
        "same face height must still reuse its cached eq font-object"
    );
    assert_eq!(
        font_get(&[font_h120, Value::keyword("height")]).unwrap(),
        Value::fixnum(120)
    );
    assert_eq!(
        font_get(&[font_h124, Value::keyword("height")]).unwrap(),
        Value::fixnum(124)
    );

    // `(clear-font-cache)` invalidates the frame's cached opened font objects.
    assert!(clear_font_cache(&mut eval, &[]).unwrap().is_nil());

    let after_clear = font_at(&mut eval, &[Value::fixnum(0), Value::NIL, probe]).unwrap();
    let after_clear_second = font_at(&mut eval, &[Value::fixnum(0), Value::NIL, probe]).unwrap();
    assert_ne!(
        after_clear, str_first,
        "clear-font-cache must invalidate the cached font-object"
    );
    assert_eq!(
        after_clear, after_clear_second,
        "subsequent font-at calls should reuse the newly cached font-object"
    );
}

#[test]
fn font_at_keeps_eq_identity_across_unrelated_face_edit_and_internal_char_font() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "JetBrains Mono",
            None,
            Some("JetBrainsMono-Regular"),
            Some(17),
            FontPxProbeResult {
                pixel_size: 14,
                height: 17,
                ascent: 13,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        match_char: Some(u32::from(' ')),
        ..Default::default()
    }));
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("   ");
    // Realize the frame's initial faces once (matching a live GUI frame after
    // first redisplay) so the subsequent unrelated face edit flips the frame
    // from warm `Cached` to `Demand` and then `internal-char-font` re-syncs it.
    eval.sync_runtime_faces_for_frame(frame_id);

    let before_edit = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();
    // Seed the per-frame `face-font` query cache so we can verify
    // `clear_face_font_query_cache` still retires it on face realization.
    let face_font_before = builtin_face_font(
        &mut eval,
        &[
            Value::symbol("default"),
            Value::make_frame(frame_id.0),
            Value::fixnum(i64::from(' ' as u32)),
        ],
    )
    .unwrap();
    assert!(face_font_before.is_string());

    // 1. Warm incremental face edit -> `font-at` (Demand) -> `internal-char-font`
    //    (hits `replace_recorded_definitions`).
    builtin_internal_set_lisp_face_attribute(
        &mut eval,
        &[
            Value::symbol("bold"),
            Value::keyword("underline"),
            Value::T,
            Value::make_frame(frame_id.0),
        ],
    )
    .unwrap();
    let after_edit = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();
    let icf = internal_char_font(&mut eval, &[Value::fixnum(1)]).unwrap();
    let after_icf = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();

    assert_eq!(
        before_edit, after_edit,
        "unrelated face edit must not break font-at eq identity"
    );
    assert_eq!(
        after_edit,
        icf.cons_car(),
        "interleaved internal-char-font after unrelated face edit must stay eq to font-at"
    );
    assert_eq!(
        after_edit, after_icf,
        "font-at after interleaved internal-char-font must stay eq"
    );

    // 2. Full face-realization invalidation (`invalidate()` + `prepare()`) also
    //    preserves opened font-object identity while clearing `font_query_cache`.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .face_realization
        .invalidate();
    let icf_after_invalidate = internal_char_font(&mut eval, &[Value::fixnum(1)]).unwrap();
    let font_after_invalidate = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();
    assert_eq!(
        before_edit,
        icf_after_invalidate.cons_car(),
        "face realization invalidate + prepare must preserve opened font-object eq identity"
    );
    assert_eq!(
        before_edit, font_after_invalidate,
        "font-at after face realization rebuild must preserve eq identity"
    );
}

#[test]
fn opened_font_object_cache_retires_on_display_host_rotation_and_avoids_delimiter_collisions() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let frame_id = ensure_selected_gui_frame(&mut eval);

    // 1. Delimiter collision test: `family = "Mono:h=a120"` with `height = None`
    //    vs `family = "Mono"` with `height = Absolute(120)` formatted to the
    //    identical string key `"<stable>@14:Mono:h=a120"` under string keys.
    let mut match_colon_family = resolved_font_match(
        "Mono:h=a120",
        Some("/fonts/same.ttf"),
        Some("Mono-Regular"),
        Some(17),
        FontPxProbeResult {
            pixel_size: 14,
            height: 17,
            ascent: 13,
            descent: 4,
            max_width: 9,
            space_width: 8,
            average_width: 8,
        },
        None,
    );
    let mut match_plain_family = match_colon_family.clone();
    match_plain_family.font.resolved.family = "Mono".to_owned();
    match_colon_family.font.resolved.identity.stable_key = "same-key".to_owned();
    match_plain_family.font.resolved.identity.stable_key = "same-key".to_owned();

    let face_no_height = RuntimeFace::new("default");
    let mut face_abs_120 = RuntimeFace::new("default");
    face_abs_120.height = Some(FaceHeight::Absolute(120));

    let first =
        realized_face_font_object(&mut eval, frame_id, &face_no_height, &match_colon_family);
    let second = realized_face_font_object(&mut eval, frame_id, &face_abs_120, &match_plain_family);
    assert_ne!(
        first, second,
        "typed RealizedFontObjectKey must not collide across ':' delimiters in family names"
    );
    assert_eq!(
        font_get(&[second, Value::keyword("family")])
            .unwrap()
            .as_bare_symbol_name(),
        Some("Mono")
    );
    assert_eq!(
        font_get(&[second, Value::keyword("height")]).unwrap(),
        Value::fixnum(120)
    );

    // 2. Display-host rotation must automatically retire cached opened font objects.
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert(" ");
    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "JetBrains Mono",
            Some("/fonts/jb.ttf"),
            Some("JetBrainsMono-Regular"),
            Some(17),
            FontPxProbeResult {
                pixel_size: 14,
                height: 17,
                ascent: 13,
                descent: 4,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        match_char: Some(u32::from(' ')),
        ..Default::default()
    }));
    let before_rotate = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();

    eval.set_display_host(Box::new(FontAtDisplayHost {
        matched: Some(resolved_font_match(
            "JetBrains Mono",
            Some("/fonts/jb.ttf"),
            Some("JetBrainsMono-Regular"),
            Some(17),
            FontPxProbeResult {
                pixel_size: 14,
                height: 17,
                ascent: 11,
                descent: 6,
                max_width: 9,
                space_width: 8,
                average_width: 8,
            },
            None,
        )),
        match_char: Some(u32::from(' ')),
        ..Default::default()
    }));
    let after_rotate = font_at(&mut eval, &[Value::fixnum(1)]).unwrap();
    assert_ne!(
        before_rotate, after_rotate,
        "rotating display host must retire stale opened_font_objects"
    );
    assert_eq!(
        after_rotate
            .as_font_data()
            .expect("opened font")
            .metrics
            .ascent,
        11,
        "rotated display host must serve fresh font metrics"
    );
}

#[test]
fn realized_font_object_key_and_ref_hash_equivalently_and_canonicalize_relative_zero() {
    use neovm_eval::emacs_core::eval::data::face::{
        OpenedFontObjectCache, RealizedFontHeightKey, RealizedFontObjectKeyRef,
        bump_font_cache_generation,
    };
    use neovm_value::gc_trace::GcTrace;
    use std::hash::{Hash, Hasher};

    fn hash_of(value: &impl Hash) -> u64 {
        let mut hasher = rustc_hash::FxHasher::default();
        value.hash(&mut hasher);
        hasher.finish()
    }

    let pos_zero = RealizedFontHeightKey::from_face_height(Some(&FaceHeight::Relative(0.0)));
    let neg_zero = RealizedFontHeightKey::from_face_height(Some(&FaceHeight::Relative(-0.0)));
    assert_eq!(
        pos_zero, neg_zero,
        "-0.0 and +0.0 relative scales must canonicalize to the same height key"
    );

    let nan_canon = RealizedFontHeightKey::from_face_height(Some(&FaceHeight::Relative(f64::NAN)));
    let nan_neg = RealizedFontHeightKey::from_face_height(Some(&FaceHeight::Relative(-f64::NAN)));
    let nan_payload = RealizedFontHeightKey::from_face_height(Some(&FaceHeight::Relative(
        f64::from_bits(0x7ff8_0000_0000_0001),
    )));
    assert_eq!(
        nan_canon, nan_neg,
        "-NaN and NaN must canonicalize identically"
    );
    assert_eq!(
        nan_canon, nan_payload,
        "distinct NaN payloads must canonicalize identically"
    );

    let mut cache = OpenedFontObjectCache::default();
    let variants = [
        (
            RealizedFontHeightKey::from_face_height(None),
            Value::fixnum(10),
        ),
        (
            RealizedFontHeightKey::from_face_height(Some(&FaceHeight::Absolute(120))),
            Value::fixnum(20),
        ),
        (
            RealizedFontHeightKey::from_face_height(Some(&FaceHeight::Relative(1.25))),
            Value::fixnum(30),
        ),
    ];

    for (height, sentinel) in variants {
        let key_ref = RealizedFontObjectKeyRef {
            stable_key: "font@path:index",
            pixel_size: 16,
            device_scale_bits: 1.0_f32.to_bits(),
            family: "Mono:h=a120",
            height,
        };
        let owned = key_ref.to_owned_key();
        assert_eq!(
            hash_of(&key_ref),
            hash_of(&owned),
            "borrowed and owned RealizedFontObjectKey must hash identically for hashbrown::Equivalent"
        );
        cache.insert(owned.clone(), sentinel);
        assert_eq!(cache.get(key_ref), Some(sentinel));
        assert_eq!(cache.get_owned(&owned), Some(sentinel));

        // Different device scale must not collide with the 1.0x entry.
        let hidpi_ref = RealizedFontObjectKeyRef {
            device_scale_bits: 2.0_f32.to_bits(),
            ..key_ref
        };
        assert_eq!(cache.get(hidpi_ref), None);
    }

    // All stored values must be traced as GC roots.
    let mut roots = Vec::new();
    cache.trace_roots(&mut roots);
    assert_eq!(roots.len(), variants.len());
    for (_, sentinel) in variants {
        assert!(roots.contains(&sentinel));
    }

    // Advancing `font_cache_generation` retires cached entries immediately.
    bump_font_cache_generation();
    let probe = RealizedFontObjectKeyRef {
        stable_key: "font@path:index",
        pixel_size: 16,
        device_scale_bits: 1.0_f32.to_bits(),
        family: "Mono:h=a120",
        height: RealizedFontHeightKey::from_face_height(None),
    };
    assert_eq!(cache.get(probe), None);
    assert_eq!(cache.get_owned(&probe.to_owned_key()), None);
}

#[test]
fn fcname_integer_size_keyval_parses_as_pixel_fixnum_like_gnu() {
    crate::test_utils::init_test_tracing();

    let size_int = font_spec_from_name("JetBrainsMono Nerd Font:size=13")
        .expect("parse :size=13")
        .expect("spec");
    assert_eq!(
        font_get(&[size_int, Value::keyword("size")]).unwrap(),
        Value::fixnum(13),
        "GNU font_parse_fcname parses integer :size=13 as pixel fixnum 13, not float 13.0"
    );

    let px_int = font_spec_from_name("JetBrainsMono Nerd Font:pixelsize=13")
        .expect("parse :pixelsize=13")
        .expect("spec");
    assert_eq!(
        font_get(&[px_int, Value::keyword("size")]).unwrap(),
        Value::fixnum(13)
    );

    let dash_pt = font_spec_from_name("JetBrainsMono Nerd Font-13")
        .expect("parse -13")
        .expect("spec");
    assert_eq!(
        font_get(&[dash_pt, Value::keyword("size")]).unwrap(),
        Value::make_float(13.0)
    );
}

#[test]
fn font_object_descriptor_preserves_style_and_identity() {
    crate::test_utils::init_test_tracing();

    let identity = ResolvedFontIdentity::from_file(
        "/fonts/TestBoldItalic.ttf",
        2,
        Some("Test-BoldItalic".to_owned()),
    );
    let mut face = RuntimeFace::new("default");
    face.family = Some(Value::string("Test Family"));
    face.weight = Some(FontWeight::BOLD);
    face.slant = Some(FontSlant::Italic);
    face.width = Some(FontWidth::Condensed);
    let fields = font_object_property_fields(&face, Some(18));
    let font_obj = finish_opened_font(
        fields,
        None,
        None,
        FontObjectMetrics {
            pixel_size: 18,
            height: 22,
            max_width: 11,
            ascent: 17,
            descent: 5,
            space_width: 11,
            average_width: 11,
        },
        None,
        identity.clone(),
    );

    let desc = font_object_descriptor(&font_obj).expect("opened font descriptor");
    assert_eq!(desc.family, "Test Family");
    assert_eq!(desc.weight, FontWeight::BOLD.css_weight());
    assert_eq!(desc.slant, FontSlant::Italic);
    assert_eq!(desc.width, FontWidth::Condensed);
    assert_eq!(desc.pixel_size.get(), 18);
    assert_eq!(desc.identity, identity);
}
