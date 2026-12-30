//! S3b.1 class 1a: a Green worker's font catalog queries reach the display
//! host's catalog. GNU answers `font-family-list`, `font-get-system-font`
//! and `clear-font-cache` on any thread (font.c, xsettings.c: no thread
//! test); before class 1a a worker had no catalog and answered nil.

use crate::emacs_core::display_host::{
    AvailableFontFamilyName, FontGlyphMetricsRepr, FontGlyphMetricsRequest, SystemFontName,
    SystemFontRole,
};
use crate::window::DisplayFrameManagerExt;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::print::print_value;
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Default)]
struct Catalog {
    cleared: Cell<u32>,
    fail_families: Cell<bool>,
    fail_coverage: Cell<bool>,
    fail_glyphs: Cell<bool>,
    glyph_queries: RefCell<Vec<FontGlyphMetricsRequest>>,
    policy: RefCell<Option<neovm_eval::emacs_core::eval::SymbolFontPolicyInputs>>,
    frame_queries: RefCell<Vec<neovm_eval::emacs_core::eval::FrameFontQuery>>,
    fail_listing: Cell<bool>,
    resizes: RefCell<Vec<(u32, u32)>>,
}

struct CatalogHost {
    state: Rc<Catalog>,
    mono: SystemFontName,
}

impl neovm_eval::emacs_core::eval::DisplayHost for CatalogHost {
    fn realize_gui_frame(
        &mut self,
        _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(
        &mut self,
        request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        self.state
            .resizes
            .borrow_mut()
            .push((request.width, request.height));
        Ok(())
    }
    fn set_clipboard_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn clipboard_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
        Ok(None)
    }
    fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn primary_selection_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
        Ok(None)
    }
    fn primary_selection_owner(
        &mut self,
    ) -> Result<neomacs_display_protocol::SelectionOwner, String> {
        Ok(neomacs_display_protocol::SelectionOwner::None)
    }
    fn system_font(&self, role: SystemFontRole) -> Option<&SystemFontName> {
        matches!(role, SystemFontRole::Monospace).then_some(&self.mono)
    }
    fn list_font_families(
        &mut self,
        _frame_id: neovm_value::display_vocab::FrameId,
        _drivers: &[neovm_value::font_driver::FontDriverKind],
    ) -> Result<Vec<AvailableFontFamilyName>, String> {
        if self.state.fail_families.get() {
            return Err("font catalog closed".to_owned());
        }
        Ok(["Neo Mono", "Neo Sans"]
            .into_iter()
            .filter_map(|name| {
                AvailableFontFamilyName::new(LispString::new(name.to_owned(), false))
            })
            .collect())
    }
    fn clear_font_cache(&mut self) {
        self.state.cleared.set(self.state.cleared.get() + 1);
    }
    fn probe_font_entity_metrics(
        &mut self,
        request: neovm_eval::emacs_core::eval::FontEntityMetricsRequest,
    ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFontEntityMetrics>, String> {
        if request.handle.map(|handle| handle.get()) != Some(3) {
            return Ok(None);
        }
        Ok(Some(
            neovm_eval::emacs_core::eval::ResolvedFontEntityMetrics {
                driver_pixel_size: neovm_eval::emacs_core::eval::DriverPixelSize::opened_strike(13),
                metrics: neovm_eval::emacs_core::eval::FontPxProbeResult {
                    pixel_size: 13,
                    height: 16,
                    ascent: 12,
                    descent: 4,
                    max_width: 9,
                    space_width: 7,
                    average_width: 7,
                },
                file: Some(LispString::new("/fonts/neo-mono.ttf".to_owned(), false)),
                capability: None,
            },
        ))
    }
    fn font_otf_capability(
        &mut self,
        file: &str,
        _index: u32,
    ) -> Result<Option<std::sync::Arc<neovm_eval::emacs_core::eval::FontOtfCapability>>, String>
    {
        Ok((file == "/fonts/neo-mono.ttf").then(|| {
            std::sync::Arc::new(neovm_eval::emacs_core::eval::FontOtfCapability {
                gsub: vec![("latn".to_owned(), vec![(None, vec!["liga".to_owned()])])],
                gpos: vec![(
                    "latn".to_owned(),
                    vec![(Some("TRK ".to_owned()), vec!["kern".to_owned()])],
                )],
            })
        }))
    }
    fn font_character_coverage(
        &mut self,
        request: crate::emacs_core::display_host::FontCoverageRequest,
    ) -> Result<crate::emacs_core::display_host::FontCoverage, String> {
        if self.state.fail_coverage.get() {
            return Err("coverage table closed".to_owned());
        }
        Ok(if request.character.code() == u32::from('a') {
            crate::emacs_core::display_host::FontCoverage::Present
        } else {
            crate::emacs_core::display_host::FontCoverage::Absent
        })
    }
    fn font_glyph_metrics(
        &mut self,
        request: FontGlyphMetricsRequest,
    ) -> Result<Vec<Option<FontGlyphMetricsRepr>>, String> {
        self.state.glyph_queries.borrow_mut().push(request.clone());
        if self.state.fail_glyphs.get() {
            return Err("glyph metrics closed".to_owned());
        }
        // Mock route fixtures only: the x fields use the independent GNU
        // sample, while the combining mark exercises zero/signed/full-code
        // transport. Native font/metric parity belongs to the GUI oracle.
        Ok(request
            .characters
            .into_iter()
            .map(|character| match character.code() {
                120 => Some(FontGlyphMetricsRepr {
                    code: 91,
                    width: 10,
                    lbearing: 0,
                    rbearing: 10,
                    ascent: 9,
                    descent: 0,
                }),
                0x0301 => Some(FontGlyphMetricsRepr {
                    code: 65_537,
                    width: 0,
                    lbearing: -2,
                    rbearing: 3,
                    ascent: 7,
                    descent: -1,
                }),
                _ => None,
            })
            .collect())
    }
    fn resolve_font_for_char(
        &mut self,
        request: crate::emacs_core::display_host::FontResolveRequest,
    ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFontMatch>, String> {
        self.resolve_font_for_char_query(neovm_eval::emacs_core::eval::CharFontQuery::from_request(
            &request,
        ))
    }
    fn synchronize_symbol_font_policy_ranges(
        &mut self,
        policy: neovm_eval::emacs_core::eval::SymbolFontPolicyInputs,
    ) {
        *self.state.policy.borrow_mut() = Some(policy);
    }
    fn resolve_font_for_char_query(
        &mut self,
        query: neovm_eval::emacs_core::eval::CharFontQuery,
    ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFontMatch>, String> {
        if query.character.code() != u32::from('a') {
            return Ok(None);
        }
        Ok(Some(neovm_eval::emacs_core::eval::ResolvedFontMatch {
            font: neo_mono_opened(13),
            glyph_code: Some(68),
        }))
    }
    fn list_fonts_for_spec(
        &mut self,
        _query: neovm_eval::emacs_core::eval::FontSpecListQuery,
        prefer: Option<neovm_eval::emacs_core::eval::FontSpecListQuery>,
        maximum: Option<usize>,
        mut filter: Option<&mut neovm_eval::emacs_core::eval::FontListFilter<'_>>,
    ) -> Result<
        Vec<neovm_eval::emacs_core::eval::ListedFontEntity>,
        neovm_eval::emacs_core::eval::FontListError,
    > {
        use neovm_eval::emacs_core::eval::FontListError;
        if self.state.fail_listing.get() {
            return Err(FontListError::Backend("font listing closed".to_owned()));
        }
        // The catalog in its own order; a PREFER family sorts first
        // (stable), as the native visitor sorts before it filters.
        let mut families = vec!["Neo Mono", "Neo Sans", "Neo Serif", "Neo Sans Wide"];
        if let Some(wanted) = prefer
            .as_ref()
            .and_then(|prefer| prefer.specification.family.as_ref())
            .and_then(LispString::as_utf8_str)
        {
            families.sort_by_key(|family| *family != wanted);
        }
        let mut listed = Vec::new();
        for (index, family) in families.into_iter().enumerate() {
            if maximum.is_some_and(|maximum| listed.len() >= maximum) {
                break;
            }
            let entity = neovm_eval::emacs_core::eval::ListedFontEntity {
                font: neovm_eval::emacs_core::eval::ResolvedFontSpecMatch {
                    coverage_handle: neovm_value::display_vocab::FontEntityHandle::new(
                        20 + index as u32,
                    ),
                    driver: Some(neovm_value::intern::intern("neo-driver")),
                    family: LispString::new(family.to_owned(), false),
                    foundry: Some(LispString::new("neo".to_owned(), false)),
                    registry: Some(LispString::new("iso10646-1".to_owned(), false)),
                    file: None,
                    weight: Some(neovm_value::display_vocab::FontWeight::from_css_weight(400)),
                    slant: neovm_value::display_vocab::FontSlant::from_gnu_numeric(100),
                    width: neovm_value::display_vocab::FontWidth::from_gnu_numeric(100),
                    spacing: Some(100),
                    postscript_name: None,
                    size: Some(neovm_eval::emacs_core::eval::EntityPixelSize::Scalable),
                },
                average_width: Some(0),
            };
            if let Some(filter) = filter.as_mut()
                && !filter(&entity).map_err(FontListError::Filter)?
            {
                continue;
            }
            listed.push(entity);
        }
        Ok(listed)
    }
    fn supports_graphical_face_attribute(
        &self,
        attribute: neovm_eval::emacs_core::eval::GraphicalFaceAttribute,
    ) -> bool {
        // An underline and a box render; a strike-through does not.
        !matches!(
            attribute,
            neovm_eval::emacs_core::eval::GraphicalFaceAttribute::StrikeThrough
        )
    }
    fn open_font_entity(
        &mut self,
        request: neovm_eval::emacs_core::eval::FontOpenEntityRequest,
    ) -> Result<Option<neovm_eval::emacs_core::eval::OpenedFontEntity>, String> {
        use neovm_eval::emacs_core::eval::FontOpeningSize;
        // find-font publishes handle 3 for Neo Mono.
        if request.handle.map(|handle| handle.get()) != Some(3) {
            return Ok(None);
        }
        let pixels = match request.size {
            FontOpeningSize::Pixels(pixels) => pixels.get(),
            _ => 13,
        };
        Ok(Some(neovm_eval::emacs_core::eval::OpenedFontEntity {
            font: neo_mono_opened(pixels),
            driver_pixel_size: neovm_eval::emacs_core::eval::DriverPixelSize::opened_strike(pixels),
            reported_size: request.reported_size.unwrap_or(i64::from(pixels)),
            spacing: Some(100),
        }))
    }
    fn font_open_point_pixels(&mut self, points: f64) -> Result<Option<i64>, String> {
        // GNU POINT_TO_PIXEL at 96 dpi.
        Ok(Some((points * 96.0 / 72.0 + 0.5).trunc() as i64))
    }
    fn resolve_frame_font(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
        request: crate::emacs_core::display_host::FrameFontRequest,
    ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, String> {
        self.resolve_frame_font_query(neovm_eval::emacs_core::eval::FrameFontQuery::from_request(
            frame_id,
            device_scale,
            &request,
        ))
    }
    fn resolve_frame_font_query(
        &mut self,
        query: neovm_eval::emacs_core::eval::FrameFontQuery,
    ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, String> {
        use neovm_eval::emacs_core::eval::FrameFontSize;
        self.state.frame_queries.borrow_mut().push(query.clone());
        // Neo Mono is also what an unnamed or other family falls back to;
        // "Absent" (and "Absent-N") opens nothing.
        if query
            .family
            .as_deref()
            .is_some_and(|family| family.starts_with("Absent"))
        {
            return Ok(None);
        }
        // Points open at 96 dpi; the default size is 13 px (or `frame_fontsize`
        // when supplied on an unsized frame-font specification).
        let pixels = match query.size {
            FrameFontSize::Default => match query.frame_fontsize {
                Some(points) => ((points.get() * 96.0 / 72.0).round() as u32).max(1),
                None => 13,
            },
            FrameFontSize::Pixels(pixels) => pixels.get(),
            FrameFontSize::Points(points) => (points.get() * 96.0 / 72.0).round() as u32,
            FrameFontSize::Relative(scale) => (13.0 * scale.get()).round() as u32,
        };
        Ok(Some(neovm_eval::emacs_core::eval::ResolvedFrameFont {
            font: neo_mono_opened(pixels),
            height_tenths: (f64::from(pixels) * 720.0 / 96.0).round() as i32,
        }))
    }
    fn resolve_font_for_spec(
        &mut self,
        request: neovm_eval::emacs_core::eval::FontSpecResolveRequest,
    ) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFontSpecMatch>, String> {
        let wanted = request
            .family
            .as_ref()
            .map(|family| family.as_bytes().to_vec());
        // "Neo Strike" is the same face published as a fixed 18px strike.
        let (family, size) = match wanted.as_deref() {
            Some(b"Neo Mono") => ("Neo Mono", None),
            Some(b"Neo Strike") => (
                "Neo Strike",
                Some(neovm_eval::emacs_core::eval::EntityPixelSize::Fixed(
                    std::num::NonZeroU32::new(18).expect("nonzero"),
                )),
            ),
            _ => return Ok(None),
        };
        Ok(Some(neovm_eval::emacs_core::eval::ResolvedFontSpecMatch {
            coverage_handle: neovm_value::display_vocab::FontEntityHandle::new(3),
            driver: Some(neovm_value::intern::intern("neo-driver")),
            family: LispString::new(family.to_owned(), false),
            foundry: Some(LispString::new("neo".to_owned(), false)),
            registry: Some(LispString::new("iso10646-1".to_owned(), false)),
            file: Some(LispString::new(
                "/fonts/neo-mono-\u{e9}.ttf".to_owned(),
                true,
            )),
            weight: Some(neovm_value::display_vocab::FontWeight::from_css_weight(700)),
            slant: neovm_value::display_vocab::FontSlant::from_gnu_numeric(100),
            width: neovm_value::display_vocab::FontWidth::from_gnu_numeric(100),
            spacing: Some(100),
            postscript_name: Some(LispString::new("NeoMono-Bold".to_owned(), false)),
            size,
        }))
    }
}

/// The catalog's one opened font, at PIXELS.
fn neo_mono_opened(pixels: u32) -> neovm_eval::emacs_core::eval::ResolvedOpenedFont {
    use neomacs_display_protocol::font::{
        FontFileAsset, FontOutlineAsset, FontReplay, FontSlantKind, ResolvedFont, ResolvedFontId,
        ResolvedFontIdentity,
    };
    let asset = FontFileAsset::new("/fonts/neo-mono.ttf", 0).expect("asset");
    let px = pixels as i32;
    neovm_eval::emacs_core::eval::ResolvedOpenedFont {
        resolved: ResolvedFont {
            id: ResolvedFontId(11),
            identity: ResolvedFontIdentity::from_file(
                "/fonts/neo-mono.ttf",
                0,
                Some("NeoMono".to_string()),
            ),
            replay: FontReplay::Swash {
                asset: FontOutlineAsset::File(asset),
            },
            family: "Neo Mono".to_string(),
            full_name: None,
            postscript_name: Some("NeoMono".to_string()),
            weight: 400,
            slant: FontSlantKind::Normal,
            width: 5,
            pixel_size: pixels as f32,
            ascent_px: 10.5,
            descent_px: 2.5,
            space_advance_px: 7.0,
            glyph_advance: Default::default(),
            spacing: Some(100),
            raster_policy: neomacs_display_protocol::FaceRasterPolicy::Unmatched,
        },
        foundry: Some(LispString::new("neo".to_owned(), false)),
        slant: neovm_value::display_vocab::FontSlant::from_gnu_numeric(100).unwrap(),
        metrics: neovm_eval::emacs_core::eval::FontPxProbeResult {
            pixel_size: pixels,
            height: px + 3,
            ascent: px - 1,
            descent: 4,
            max_width: px * 2 / 3,
            space_width: px / 2,
            average_width: px / 2,
        },
        capability: None,
    }
}

/// A hosted Green World with the catalog host (cut-4b activation).
fn hosted() -> (Context, Rc<Catalog>) {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_variable("noninteractive", Value::NIL);
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    let state = Rc::new(Catalog::default());
    ev.set_display_host(Box::new(CatalogHost {
        state: Rc::clone(&state),
        mono: SystemFontName::new("Neo Mono 11".to_owned()).unwrap(),
    }));
    (ev, state)
}

fn eval(ev: &mut Context, form: &str) -> String {
    match ev.eval_str(form) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn on_worker(form: &str) -> String {
    format!(
        "(thread-join (make-thread (lambda () \
           (condition-case e {form} (error (list 'err (car (cdr e))))))))"
    )
}

/// `font-get-system-font` and `font-get-system-normal-font` exist only where
/// GNU builds `xsettings.c` (X and pgtk), so the catalog row is narrower
/// elsewhere.
const QUERIES: &str = if cfg!(target_os = "linux") {
    "(list (font-family-list) (font-get-system-font) \
           (font-get-system-normal-font))"
} else {
    "(list (font-family-list))"
};

#[test]
fn a_worker_reads_the_font_catalog_like_main() {
    let (mut ev, _state) = hosted();
    let on_main = eval(&mut ev, QUERIES);
    let expected = if cfg!(target_os = "linux") {
        "((\"Neo Mono\" \"Neo Sans\") \"Neo Mono 11\" nil)"
    } else {
        "((\"Neo Mono\" \"Neo Sans\"))"
    };
    assert_eq!(on_main, expected);
    assert_eq!(eval(&mut ev, &on_worker(QUERIES)), on_main);
}

#[test]
fn a_workers_clear_font_cache_reaches_the_host() {
    let (mut ev, state) = hosted();
    assert_eq!(eval(&mut ev, &on_worker("(clear-font-cache)")), "nil");
    assert_eq!(state.cleared.get(), 1);
}

#[test]
fn a_worker_sees_the_catalogs_error_like_main() {
    let (mut ev, state) = hosted();
    state.fail_families.set(true);
    let main = eval(
        &mut ev,
        "(condition-case e (font-family-list) (error (car (cdr e))))",
    );
    assert_eq!(main, "\"font catalog closed\"");
    assert_eq!(
        eval(&mut ev, &on_worker("(font-family-list)")),
        format!("(err {main})")
    );
}

/// Lead note on 1a, end to end: the scheduler delivers a quit to a worker
/// while its routed font-size query (`font-match-p` with a float size) is
/// waiting on main; `font-match-p` delivers the quit instead of answering.
/// The interruption is the host service's own terminal, injected through
/// the test-support hook (compiled only for tests and test-support).
#[test]
fn a_quit_during_a_workers_font_size_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, _state) = hosted();
    let form = "(thread-join (make-thread (lambda () \
                  (condition-case nil \
                      (list 'answered (font-match-p (font-spec :size 12.0) (font-spec :size 16))) \
                    (quit 'quit-delivered)))))";
    // Control: without an interruption the worker answers.
    assert!(eval(&mut ev, form).starts_with("(answered"));
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, form), "quit-delivered");
    // The interruption settled exactly one hop.
    assert!(eval(&mut ev, form).starts_with("(answered"));
}

/// S3b.1 class 1b: `find-font` matching through the encoded carrier. The
/// worker's entity is the entity main builds from the same match.
#[test]
fn a_workers_find_font_matches_like_main() {
    let (mut ev, _state) = hosted();
    let form = "(let ((e (find-font (font-spec :family \"Neo Mono\")))) \
                  (list (font-get e :family) (font-get e :foundry) (font-get e :weight) \
                        (font-get e :registry) (null (find-font (font-spec :family \"Absent\")))))";
    let on_main = eval(&mut ev, form);
    assert_eq!(on_main, "(Neo\\ Mono neo bold iso10646-1 t)");
    assert_eq!(eval(&mut ev, &on_worker(form)), on_main);
}

/// S3b.1 class 1b-ii: `font-info` (metrics probe plus the OpenType
/// capability from the font file) on a worker equals main's.
#[test]
fn a_workers_font_info_matches_main() {
    let (mut ev, _state) = hosted();
    let form = "(font-info (find-font (font-spec :family \"Neo Mono\")))";
    let on_main = eval(&mut ev, form);
    assert!(
        on_main.contains("opentype") && on_main.contains("kern"),
        "{on_main}"
    );
    assert_eq!(eval(&mut ev, &on_worker(form)), on_main);
}

/// S3b.1 class 1b-ii: `font-has-char-p` asks the host for one font's
/// coverage; a worker answers like main, and a refusal is main's error.
#[test]
fn a_workers_font_has_char_p_matches_main() {
    let (mut ev, state) = hosted();
    let form = "(let ((e (find-font (font-spec :family \"Neo Mono\")))) \
                  (list (font-has-char-p e ?a) (font-has-char-p e ?z)))";
    assert_eq!(eval(&mut ev, form), "(t nil)");
    assert_eq!(eval(&mut ev, &on_worker(form)), "(t nil)");
    state.fail_coverage.set(true);
    let failing = "(font-has-char-p (find-font (font-spec :family \"Neo Mono\")) ?a)";
    let main = eval(
        &mut ev,
        &format!("(condition-case e {failing} (error (car (cdr e))))"),
    );
    assert_eq!(main, "\"coverage table closed\"");
    assert_eq!(eval(&mut ev, &on_worker(failing)), format!("(err {main})"));
}

#[test]
fn font_get_glyphs_routes_the_opened_identity_and_selected_character_batch() {
    let (mut ev, state) = hosted();
    let form = r#"(let ((font (open-font (find-font (font-spec :family "Neo Mono")) 16)))
                   (font-get-glyphs font 1 4 [?q ?x #x0301 #x3fffff ?z]))"#;
    // This is an independently specified public vector, not a helper's
    // projection of the request/reply. Missing coverage is nil, while a
    // present zero-width glyph retains its own metrics and slice index.
    let expected = "[[0 0 120 91 10 0 10 9 0 nil] [1 1 769 65537 0 -2 3 7 -1 nil] nil]";
    assert_eq!(eval(&mut ev, form), expected, "local registered primitive");
    assert_eq!(eval(&mut ev, &on_worker(form)), expected, "Green worker");

    let queries = state.glyph_queries.borrow();
    assert_eq!(queries.len(), 2, "one character batch per public call");
    let identity = neo_mono_opened(16).resolved.identity;
    for query in queries.iter() {
        assert_eq!(
            query.identity, identity,
            "retain the opened file/face identity"
        );
        assert_eq!(query.pixel_size.get(), 16);
        assert_eq!(
            query
                .characters
                .iter()
                .map(|ch| ch.code())
                .collect::<Vec<_>>(),
            [120, 0x0301, 0x3fffff],
            "send only the selected Emacs characters, in order",
        );
    }
}

#[test]
fn font_get_glyphs_rejects_invalid_current_buffer_region_before_host_metrics() {
    let (mut ev, state) = hosted();
    // This display-only runtime deliberately refuses the core current-buffer
    // subr. Bind the fixture's canonical buffer object without that dependency.
    let buffer = ev.edit.buffers.current_buffer_id().expect("fixture buffer");
    ev.set_variable("glyph-route-buffer", Value::make_buffer(buffer));
    let form = r#"(let ((font (open-font (find-font (font-spec :family "Neo Mono")) 16)))
                   (condition-case err (font-get-glyphs font 0 1)
                     (args-out-of-range
                      (list (car err) (eq (nth 1 err) glyph-route-buffer)
                            (nth 2 err) (nth 3 err)))))"#;
    let expected = "(args-out-of-range t 0 1)";
    assert_eq!(eval(&mut ev, form), expected, "local registered primitive");
    assert_eq!(eval(&mut ev, &on_worker(form)), expected, "Green worker");
    assert!(
        state.glyph_queries.borrow().is_empty(),
        "invalid buffer bounds must fail before any metrics batch",
    );
}

#[test]
fn font_get_glyphs_checks_both_array_endpoint_types_before_bounds() {
    let (mut ev, state) = hosted();
    // The literal is 2^100; constructing it must not call the absent core expt.
    let form = r#"(let ((font (open-font (find-font (font-spec :family "Neo Mono")) 16)))
                   (list
                    (mapcar (lambda (object)
                              (list
                               (condition-case err (font-get-glyphs font 99 'bad object)
                                 (error err))
                               (condition-case err (font-get-glyphs font 'first 'bad object)
                                 (error err))))
                            (list "x" [?x]))
                    (let ((big 1267650600228229401496703205376))
                      (condition-case err (font-get-glyphs font big nil "x")
                        (wrong-type-argument
                         (list (car err) (nth 1 err) (eq (nth 2 err) big)))))
                    (font-get-glyphs font nil nil "")
                    (font-get-glyphs font nil nil [])))"#;
    let expected = "((((wrong-type-argument integerp bad) (wrong-type-argument integerp first)) \
                     ((wrong-type-argument integerp bad) (wrong-type-argument integerp first))) \
                    (wrong-type-argument integerp t) nil nil)";
    assert_eq!(eval(&mut ev, form), expected, "local registered primitive");
    assert_eq!(eval(&mut ev, &on_worker(form)), expected, "Green worker");
    assert!(
        state.glyph_queries.borrow().is_empty(),
        "invalid endpoints and empty slices must not request host metrics",
    );
}

#[test]
fn font_get_glyphs_host_refusal_reaches_main_and_worker() {
    let (mut ev, state) = hosted();
    state.fail_glyphs.set(true);
    let form = r#"(let ((font (open-font (find-font (font-spec :family "Neo Mono")) 16)))
                   (font-get-glyphs font 0 1 "x"))"#;
    let main = eval(&mut ev, &format!("(condition-case e {form} (error e))"));
    assert_eq!(main, "(error \"glyph metrics closed\")");
    assert_eq!(
        eval(&mut ev, &on_worker(form)),
        "(err \"glyph metrics closed\")",
    );
    assert_eq!(state.glyph_queries.borrow().len(), 2);
}

#[test]
fn a_quit_during_a_workers_glyph_metrics_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, state) = hosted();
    eval(
        &mut ev,
        r#"(setq glyph-route-font
                  (open-font (find-font (font-spec :family "Neo Mono")) 16))"#,
    );
    // Open before injecting the interruption, so the next worker host hop
    // is the glyph batch rather than font discovery/opening.
    let form = r#"(thread-join (make-thread (lambda ()
                   (condition-case nil
                       (list 'answered (font-get-glyphs glyph-route-font 0 1 "x"))
                     (quit 'quit-delivered)))))"#;
    let expected = "(answered [[0 0 120 91 10 0 10 9 0 nil]])";
    assert_eq!(eval(&mut ev, form), expected);
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, form), "quit-delivered");
    assert_eq!(eval(&mut ev, form), expected, "interruption is not sticky");
    assert_eq!(state.glyph_queries.borrow().len(), 2);
}

/// S3b.1 class 1b-iii: per-character font resolution (`internal-char-font`,
/// `face-font`) reads the face and the symbol-font policy on the worker and
/// asks main's catalog; the worker's answers equal main's.
#[test]
fn a_workers_char_font_queries_match_main() {
    let (mut ev, _state) = hosted();
    let form = "(let ((f (internal-char-font nil ?a))) \
                  (list (and (consp f) (font-get (car f) :family)) (cdr-safe f) \
                        (internal-char-font nil ?z) \
                        (face-font 'default nil ?a)))";
    let on_main = eval(&mut ev, form);
    assert!(on_main.contains("68"), "main resolved a glyph: {on_main}");
    assert_eq!(eval(&mut ev, &on_worker(form)), on_main);
}

/// The worker reads GNU's symbol-font inputs (`use-default-font-for-symbols`
/// and `char-script-table`, fontset.c face_for_char) in its own dynamic
/// environment and the host applies them before selecting the font.
#[test]
fn a_workers_symbol_font_policy_reaches_the_host() {
    let (mut ev, state) = hosted();
    assert_eq!(
        eval(
            &mut ev,
            &on_worker(
                "(let ((use-default-font-for-symbols nil)) (consp (internal-char-font nil ?a)))"
            )
        ),
        "t"
    );
    let policy = state
        .policy
        .borrow()
        .clone()
        .expect("the host saw the policy");
    assert!(!policy.use_primary_font, "the worker's let-binding crossed");
    assert!(policy.symbol_ranges.is_empty());
}

/// S3b.1 class 1b-iv: a frame's `font` parameter (GNU `x_set_font` through
/// `font_load_for_lface`) opens on main's catalog from a worker, and the
/// frame and its default face end as they do when main sets the same font.
/// Each side runs on its own fresh World so neither reuses the other's
/// opened font.
const FRAME_FONT: &str = "(progn (modify-frame-parameters nil '((font . \"Neo Mono-12\"))) \
                            (list (frame-parameter nil 'font) \
                                  (frame-char-width) (frame-char-height) \
                                  (internal-get-lisp-face-attribute 'default :family (selected-frame)) \
                                  (internal-get-lisp-face-attribute 'default :height (selected-frame))))";

/// FORM's printed result on main of a fresh hosted World, and the frame
/// font queries its host saw. The World is dropped before returning: one
/// installed heap per thread.
fn on_fresh_main(form: &str) -> (String, Vec<neovm_eval::emacs_core::eval::FrameFontQuery>) {
    let (mut ev, state) = hosted();
    let printed = eval(&mut ev, form);
    drop(ev);
    let queries = state.frame_queries.borrow().clone();
    (printed, queries)
}

#[test]
fn a_workers_frame_font_parameter_matches_main() {
    let on_main = on_fresh_main(FRAME_FONT).0;
    assert_eq!(
        on_main,
        "(\"-neo-Neo Mono-regular-normal-normal-*-16-*-*-*-m-0-iso10646-1\" 8 19 \"Neo Mono\" 120)",
        "main opened the host's 12 pt font"
    );
    let (mut ev, state) = hosted();
    assert_eq!(eval(&mut ev, &on_worker(FRAME_FONT)), on_main);
    assert!(
        state
            .frame_queries
            .borrow()
            .iter()
            .any(|query| query.family.as_deref() == Some("Neo Mono")),
        "the worker's request reached the host"
    );
}

#[test]
fn a_workers_unsized_frame_font_rechecks_fontsize_after_the_host_hop() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let (mut ev, state) = hosted();
    let open = "(modify-frame-parameters nil '((font . \"Neo Mono\")))";
    assert_eq!(
        eval(&mut ev, "(modify-frame-parameters nil '((fontsize . 12)))"),
        "nil"
    );
    park_worker_at_next_host_call_return_for_test(&mut ev, "font-worker", open);
    assert_eq!(state.frame_queries.borrow().len(), 1);
    assert_eq!(
        eval(&mut ev, "(modify-frame-parameters nil '((fontsize . 18)))"),
        "nil"
    );
    assert_eq!(eval(&mut ev, open), "nil");
    let height = "(frame-char-height)";
    let current = eval(&mut ev, height);
    assert_eq!(eval(&mut ev, "(thread-join font-worker)"), "nil");
    assert_eq!(eval(&mut ev, height), current);
}

/// A font the catalog cannot open is GNU's "not defined" error on both.
#[test]
fn a_workers_undefined_frame_font_errors_like_main() {
    let (mut ev, _state) = hosted();
    let form = "(modify-frame-parameters nil '((font . \"Absent-12\")))";
    let main = eval(
        &mut ev,
        &format!("(condition-case e {form} (error (car (cdr e))))"),
    );
    assert_eq!(main, "\"Font `Absent-12' is not defined\"");
    assert_eq!(eval(&mut ev, &on_worker(form)), format!("(err {main})"));
}

/// A face's `:font` (GNU `internal-set-lisp-face-attribute`, xfaces.c)
/// opens on main's catalog from a worker.
#[test]
fn a_workers_face_font_attribute_matches_main() {
    let form = "(progn (internal-set-lisp-face-attribute 'default :font \"Neo Mono-16\" (selected-frame)) \
                  (list (internal-get-lisp-face-attribute 'default :height (selected-frame)) (frame-char-height) \
                        (condition-case e \
                            (internal-set-lisp-face-attribute 'default :font \"Absent-9\" (selected-frame)) \
                          (error (cdr e)))))";
    let on_main = on_fresh_main(form).0;
    assert!(
        on_main.starts_with("(158 24 (\"Font not available\""),
        "main opened the host's 16 pt font, then refused the absent one: {on_main}"
    );
    let (mut ev, _state) = hosted();
    assert_eq!(eval(&mut ev, &on_worker(form)), on_main);
}

/// The default face's `:height` re-opens the frame font (GNU
/// `recompute_basic_faces` after a default-face change): a worker's change
/// reaches the host with the same size main's does.
#[test]
fn a_workers_default_face_height_reopens_the_frame_font_like_main() {
    let form = "(progn (internal-set-lisp-face-attribute 'default :family \"Neo Mono\" (selected-frame)) \
                  (internal-set-lisp-face-attribute 'default :height 180 (selected-frame)) \
                  (list (frame-char-height) (internal-get-lisp-face-attribute 'default :height (selected-frame))))";
    let (on_main, main_queries) = on_fresh_main(form);
    assert_eq!(on_main, "(27 180)", "main reopened at 18 pt");
    let (mut ev, state) = hosted();
    assert_eq!(eval(&mut ev, &on_worker(form)), on_main);
    assert_eq!(
        state.frame_queries.borrow().last(),
        main_queries.last(),
        "the same last query reached the host"
    );
}

/// A quit while a worker's frame-font request waits on main is delivered,
/// and the frame keeps its font.
#[test]
fn a_quit_during_a_workers_frame_font_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, _state) = hosted();
    let before = eval(&mut ev, "(frame-char-height)");
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    let form = "(thread-join (make-thread (lambda () \
                  (condition-case nil \
                      (progn (modify-frame-parameters nil '((font . \"Neo Mono-30\"))) 'answered) \
                    (quit 'quit-delivered)))))";
    assert_eq!(eval(&mut ev, form), "quit-delivered");
    assert_eq!(eval(&mut ev, "(frame-char-height)"), before);
}

/// S3b.1 class 1b-v: `open-font` opens on main's catalog from a worker and
/// the worker builds the font object in its own heap; it equals main's
/// object property for property, and GNU's per-entity cache makes a second
/// open `eq` on the same owner.
const OPEN_FONT: &str = "(let* ((e (find-font (font-spec :family \"Neo Mono\"))) \
                               (f (open-font e 20)) (g (open-font e 12.0))) \
                          (list (font-xlfd-name f) (font-get f :size) (font-get g :size) \
                                (aref (query-font f) 2) (aref (query-font g) 2) \
                                (eq f (open-font e 20)) \
                                (condition-case e (open-font (font-spec :family \"Neo Mono\") 20) \
                                  (wrong-type-argument (car (cdr e))))))";

#[test]
fn a_workers_open_font_matches_main() {
    let on_main = on_fresh_main(OPEN_FONT).0;
    assert_eq!(
        on_main,
        "(\"-neo-Neo Mono-regular-normal-normal-*-20-*-*-*-m-0-iso10646-1\" 20 16 20 16 t font-entity)",
        "main opened the host's entity at 20 px and at 12 pt (16 px)"
    );
    let (mut ev, _state) = hosted();
    assert_eq!(eval(&mut ev, &on_worker(OPEN_FONT)), on_main);
}

/// GNU font_match_p's `:script` arm asks an opened font for each
/// representative character (font.c font_spec_match via font_encode_char):
/// a worker's `open-font` object answers through main's coverage table as
/// main's does. Deferred from 1b-ii, which had no worker-opened font.
#[test]
fn a_workers_opened_font_answers_script_matches_like_main() {
    let form = "(progn (setq script-representative-chars '((latin ?a) (greek ?z))) \
                  (let ((f (open-font (find-font (font-spec :family \"Neo Mono\")) 13))) \
                    (list (font-match-p (font-spec :script 'latin) f) \
                          (font-match-p (font-spec :script 'greek) f))))";
    let on_main = on_fresh_main(form).0;
    assert_eq!(on_main, "(t nil)");
    let (mut ev, _state) = hosted();
    assert_eq!(eval(&mut ev, &on_worker(form)), on_main);
}

/// A quit while a worker's open waits on main is delivered. Main finds the
/// entity first, so the open is the worker's one host call.
#[test]
fn a_quit_during_a_workers_open_font_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, _state) = hosted();
    eval(
        &mut ev,
        "(setq neo-entity (find-font (font-spec :family \"Neo Mono\")))",
    );
    let form = "(thread-join (make-thread (lambda () \
                  (condition-case nil (list 'answered (font-get (open-font neo-entity 20) :size)) \
                    (quit 'quit-delivered)))))";
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, form), "quit-delivered");
    // The interruption settled exactly one hop, and nothing was cached.
    assert_eq!(eval(&mut ev, form), "(answered 20)");
}

/// S3b.1 class 1b-vi: `display-supports-face-attributes-p` on a GUI frame
/// (GNU `gui_supports_face_attributes_p`, xfaces.c) asks the renderer for the
/// requested features and opens the default and requested fonts; a worker
/// answers as main does.
const FACE_SUPPORT: &str = "(progn \
      (list (display-supports-face-attributes-p '(:underline t)) \
            (display-supports-face-attributes-p '(:strike-through t)) \
            (display-supports-face-attributes-p '(:height 200)) \
            (display-supports-face-attributes-p '(:family \"Absent\"))))";

#[test]
fn a_workers_display_supports_face_attributes_matches_main() {
    let on_main = on_fresh_main(FACE_SUPPORT).0;
    assert_eq!(
        on_main, "(t nil t nil)",
        "renderer feature yes/no, a different opened font, no font"
    );
    let (mut ev, _state) = hosted();
    assert_eq!(eval(&mut ev, &on_worker(FACE_SUPPORT)), on_main);
}

/// A quit while a worker's feature query waits on main is delivered.
#[test]
fn a_quit_during_a_workers_face_support_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, _state) = hosted();
    let form = "(thread-join (make-thread (lambda () \
                  (condition-case nil \
                      (list 'answered (display-supports-face-attributes-p '(:underline t))) \
                    (quit 'quit-delivered)))))";
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, form), "quit-delivered");
    assert_eq!(eval(&mut ev, form), "(answered t)");
}

/// S3b.1 class 1c: `list-fonts` from a worker lists main's catalog in the
/// host's PREFER order, then drops `face-ignored-fonts` and truncates to NUM
/// on the worker (GNU Flist_fonts: font_list_entities filters, then
/// font_sort_entities, then the first NUM); the answer equals main's, where
/// the host filters and truncates in its visitor.
const LIST_FONTS: &str = "(progn (setq face-ignored-fonts '(\"Neo Sans-\")) \
      (list (mapcar (lambda (e) (font-get e :family)) (list-fonts (font-spec))) \
            (mapcar (lambda (e) (font-get e :family)) (list-fonts (font-spec) nil 2)) \
            (mapcar (lambda (e) (font-get e :family)) \
                    (list-fonts (font-spec) nil 2 (font-spec :family \"Neo Serif\"))) \
            (font-get (car (list-fonts (font-spec) nil 1)) :type) \
            (list-fonts (font-spec) nil 0)))";

#[test]
fn a_workers_list_fonts_matches_main() {
    let on_main = on_fresh_main(LIST_FONTS).0;
    assert_eq!(
        on_main,
        "((Neo\\ Mono Neo\\ Serif Neo\\ Sans\\ Wide) (Neo\\ Mono Neo\\ Serif) (Neo\\ Serif Neo\\ Mono) neo-driver nil)",
        "ignored fonts dropped before NUM, PREFER first, the driver symbol kept"
    );
    let (mut ev, _state) = hosted();
    assert_eq!(eval(&mut ev, &on_worker(LIST_FONTS)), on_main);
}

/// A listing refusal is main's `(error MESSAGE)` on a worker too.
#[test]
fn a_worker_sees_the_listing_error_like_main() {
    let (mut ev, state) = hosted();
    state.fail_listing.set(true);
    let form = "(list-fonts (font-spec))";
    let main = eval(
        &mut ev,
        &format!("(condition-case e {form} (error (car (cdr e))))"),
    );
    assert_eq!(main, "\"font listing closed\"");
    assert_eq!(eval(&mut ev, &on_worker(form)), format!("(err {main})"));
}

/// A quit while a worker's listing waits on main is delivered.
#[test]
fn a_quit_during_a_workers_list_fonts_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, _state) = hosted();
    let form = "(thread-join (make-thread (lambda () \
                  (condition-case nil (list 'answered (length (list-fonts (font-spec)))) \
                    (quit 'quit-delivered)))))";
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, form), "quit-delivered");
    assert_eq!(eval(&mut ev, form), "(answered 4)");
}

/// GNU `gui_set_font` ends in `adjust_frame_size (..., Qfont)` (frame.c),
/// which asks the window system to keep the text grid at the new font's
/// size. A worker's font change requests the same native resize as main's
/// (deferred until its frame borrow ends, as class 2b resizes are).
#[test]
fn a_workers_font_change_requests_mains_implied_resize() {
    let form = "(progn (modify-frame-parameters nil '((font . \"Neo Mono-24\"))) \
                  (frame-char-height))";
    let (mut main_ev, main_state) = hosted();
    let on_main = eval(&mut main_ev, form);
    drop(main_ev);
    let main_resizes = main_state.resizes.borrow().clone();
    assert_eq!(main_resizes.len(), 1, "main requested one implied resize");
    let (mut ev, state) = hosted();
    assert_eq!(eval(&mut ev, &on_worker(form)), on_main);
    drop(ev);
    assert_eq!(*state.resizes.borrow(), main_resizes);
}

/// S3b.1 hop-roots: GNU's `:script` arm walks `script-representative-chars`
/// one coverage query per character, a host hop each on a worker. While
/// the worker is parked at the first query's return, main drops the only
/// reference to the list it is walking (the variable), collects and reuses
/// the cells. The walked entry is rooted across the hops, so the worker
/// answers from the list it started with, as main does.
#[test]
fn a_workers_script_walk_keeps_its_list_rooted_across_a_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let setup = "(setq neo-font (open-font (find-font (font-spec :family \"Neo Mono\")) 13) \
                       script-representative-chars (list (cons 'latin (list ?a ?a ?a))))";
    let query = "(font-match-p (font-spec :script 'latin) neo-font)";
    let (mut ev, _state) = hosted();
    eval(&mut ev, setup);
    assert_eq!(eval(&mut ev, query), "t", "main: ?a is covered");
    park_worker_at_next_host_call_return_for_test(&mut ev, "script-worker", query);
    eval(
        &mut ev,
        "(setq script-representative-chars (list (cons 'latin (list ?z))))",
    );
    ev.gc_collect_exact();
    eval(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (cons 999 999) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    assert_eq!(eval(&mut ev, "(thread-join script-worker)"), "t");
}

/// Collect exactly, reuse the freed cells, and collect again, while a
/// worker is parked at a served host call (S3b.1 hop-roots rows).
fn collect_and_churn(ev: &mut Context) {
    ev.gc_collect_exact();
    eval(
        ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (cons 999 999) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
}

/// `font-info` on a font name builds a fresh entity (find-font), then reads
/// its fields after the metrics and capability hops.
#[test]
fn a_workers_font_info_keeps_its_fresh_entity_rooted_across_a_hop_gc() {
    use neovm_eval::test_support::authority::{
        advance_parked_worker_to_next_host_call_return_for_test,
        park_worker_at_next_host_call_return_for_test,
    };
    let form = "(font-info \"Neo Mono-13\")";
    let on_main = on_fresh_main(form).0;
    let (mut ev, _state) = hosted();
    // The find-font hop, the metrics hop, then the capability hop, with the
    // fresh entity and the fresh file name held.
    park_worker_at_next_host_call_return_for_test(&mut ev, "info-worker", form);
    advance_parked_worker_to_next_host_call_return_for_test(&mut ev, "info-worker");
    advance_parked_worker_to_next_host_call_return_for_test(&mut ev, "info-worker");
    collect_and_churn(&mut ev);
    assert_eq!(eval(&mut ev, "(thread-join info-worker)"), on_main);
}

/// The live frame-font loop parses the font name into a fresh spec and reads
/// it after the first opening fails, for GNU's whole-name retry.
#[test]
fn a_workers_frame_font_retry_keeps_its_fresh_spec_rooted_across_a_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let form = "(condition-case e (modify-frame-parameters nil '((font . \"Absent-12\"))) \
                  (error (car (cdr e))))";
    let on_main = on_fresh_main(form).0;
    assert_eq!(on_main, "\"Font `Absent-12' is not defined\"");
    let (mut ev, state) = hosted();
    park_worker_at_next_host_call_return_for_test(&mut ev, "retry-worker", form);
    assert_eq!(
        state.frame_queries.borrow().len(),
        1,
        "parked at the first opening"
    );
    collect_and_churn(&mut ev);
    assert_eq!(eval(&mut ev, "(thread-join retry-worker)"), on_main);
    assert_eq!(state.frame_queries.borrow().len(), 2, "the retry ran");
}

/// `x-list-fonts` with FACE parses the pattern into a fresh spec, opens the
/// face's font, then sizes and lists the spec.
#[test]
fn a_workers_x_list_fonts_keeps_its_fresh_spec_rooted_across_a_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let form = "(x-list-fonts \"-*-Neo Mono-*\" 'default)";
    let on_main = on_fresh_main(form).0;
    let (mut ev, state) = hosted();
    park_worker_at_next_host_call_return_for_test(&mut ev, "xlf-worker", form);
    assert_eq!(
        state.frame_queries.borrow().len(),
        1,
        "parked at the FACE opening"
    );
    collect_and_churn(&mut ev);
    assert_eq!(eval(&mut ev, "(thread-join xlf-worker)"), on_main);
}

/// `open-font` re-reads the entity after its hop: a font another owner
/// opened and cached meanwhile is the one returned (GNU keeps one opened
/// object per entity and size), and nothing stale is written back.
#[test]
fn a_workers_open_font_sees_the_entity_as_it_is_after_the_hop() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let (mut ev, _state) = hosted();
    eval(
        &mut ev,
        "(setq neo-entity (find-font (font-spec :family \"Neo Mono\")))",
    );
    park_worker_at_next_host_call_return_for_test(
        &mut ev,
        "open-worker",
        "(open-font neo-entity 20)",
    );
    eval(&mut ev, "(setq main-opened (open-font neo-entity 20))");
    collect_and_churn(&mut ev);
    assert_eq!(
        eval(
            &mut ev,
            "(list (eq (thread-join open-worker) main-opened) (eq (open-font neo-entity 20) main-opened))"
        ),
        "(t t)"
    );
}

/// `display-supports-face-attributes-p` reads the default and requested
/// faces' Values across its font openings; main replacing the default
/// face's family meanwhile does not free what the worker reads.
#[test]
fn a_workers_face_support_keeps_its_faces_rooted_across_a_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let form = "(display-supports-face-attributes-p '(:height 200))";
    let (mut ev, state) = hosted();
    let frame = ev.frame_manager().selected_frame().expect("a frame").id;
    eval(
        &mut ev,
        "(internal-set-lisp-face-attribute 'default :family (copy-sequence \"Neo Mono\") (selected-frame))",
    );
    crate::emacs_core::xfaces::sync_runtime_face_table_from_frame_lisp_faces(&mut ev, frame);
    assert_eq!(eval(&mut ev, form), "t", "main");
    let before = state.frame_queries.borrow().len();
    park_worker_at_next_host_call_return_for_test(&mut ev, "support-worker", form);
    assert_eq!(
        state.frame_queries.borrow().len(),
        before + 1,
        "parked at the first opening"
    );
    // Replace the default family in the Lisp face and in the runtime face
    // table the worker resolved its faces from: the old family is now held
    // only by the worker.
    eval(
        &mut ev,
        "(internal-set-lisp-face-attribute 'default :family (copy-sequence \"Neo Serif\") (selected-frame))",
    );
    crate::emacs_core::xfaces::sync_runtime_face_table_from_frame_lisp_faces(&mut ev, frame);
    collect_and_churn(&mut ev);
    assert_eq!(eval(&mut ev, "(thread-join support-worker)"), "t");
}

/// GNU `font_open_entity` opens a fixed-size entity at its own size whatever
/// `open-font`'s operand (`src/font.c:2943-2944`), stores that size as the
/// object's `:size`, and caches the object per final pixel size, so every
/// operand returns the same object. On a scalable entity an explicit 0
/// becomes 120 (`Fopen_font`), the same object as 120 itself.
#[test]
fn open_font_uses_a_fixed_entity_size_and_caches_by_final_pixel_size() {
    let form = "(let* ((strike (find-font (font-spec :family \"Neo Strike\"))) \
                       (a (open-font strike 20)) (b (open-font strike 9.0)) (c (open-font strike)) \
                       (mono (find-font (font-spec :family \"Neo Mono\")))) \
                  (list (font-get strike :size) (font-get a :size) (aref (query-font a) 2) \
                        (eq a b) (eq a c) \
                        (eq (open-font mono 0) (open-font mono 120))))";
    assert_eq!(on_fresh_main(form).0, "(18 18 18 t t t)");
}

/// GNU `ftfont_pattern_entity` (`src/ftfont.c:235,307`),
/// `macfont_descriptor_entity` (`src/macfont.m:969`), and `font_make_object`
/// (`src/font.c:233-235`) propagate `FONT_EXTRA_INDEX` from `font-spec` to
/// `font-entity` (`list-fonts` / `find-font`) and copy it via `Fcopy_alist`
/// onto each newly opened `font-object`.
#[test]
fn font_extra_properties_propagate_through_list_find_and_open_font() {
    let form = "(let* ((spec (font-spec :family \"Neo Mono\" :lang 'en :script 'latin :user-spec \"u\" :otf '(dev2 nil (rphf)))) \
                       (_ (font-put spec 'spec-custom '(1 2))) \
                       (listed (car (list-fonts spec))) \
                       (found (find-font spec)) \
                       (e-default-file (font-get found :file)) \
                       (e-default-full (font-get found :full-name)) \
                       (_ (font-put found 'entity-prop '(3 4))) \
                       (_ (font-put found 'family 'plain-sym)) \
                       (_ (font-put found :file \"custom-ent-file\")) \
                       (_ (font-put found :full-name \"custom-ent-full\")) \
                       (f14 (open-font found 14)) \
                       (g-lang (font-get f14 :lang)) \
                       (g-script (font-get f14 :script)) \
                       (g-user (font-get f14 :user-spec)) \
                       (g-otf (font-get f14 :otf)) \
                       (g-spec-custom (font-get f14 'spec-custom)) \
                       (g-entity-prop (font-get f14 'entity-prop)) \
                       (g-fam-sym (font-get f14 'family)) \
                       (g-fam-kw (font-get f14 :family)) \
                       (g-file (font-get f14 :file)) \
                       (g-full (font-get f14 :full-name)) \
                       (_ (font-put f14 'entity-prop 'mutated-on-obj)) \
                       (e-after-obj-mut (font-get found 'entity-prop)) \
                       (_ (font-put found 'entity-prop 'updated-on-entity)) \
                       (f14-cached (open-font found 14)) \
                       (f14-eq (eq f14 f14-cached)) \
                       (f14-after-ent-mut (font-get f14-cached 'entity-prop)) \
                       (f16 (open-font found 16)) \
                       (f16-prop (font-get f16 'entity-prop)) \
                       (spec2 (font-spec :family \"Neo Mono\" :foo 1 :foo 2 'neomacs-opened-fonts '((14 . bogus)))) \
                       (_ (font-put spec2 :file \"spec-file\")) \
                       (_ (font-put spec2 :full-name \"spec-full\")) \
                       (e2 (find-font spec2)) \
                       (f2 (open-font e2 14))) \
                  (list (font-get listed :lang) (font-get listed :otf) (font-get listed 'spec-custom) \
                        e-default-file e-default-full \
                        g-lang g-script g-user g-otf g-spec-custom g-entity-prop \
                        g-fam-sym g-fam-kw g-file g-full \
                        e-after-obj-mut f14-eq f14-after-ent-mut f16-prop \
                        (font-get spec2 :foo) (font-get e2 :foo) (font-get f2 :foo) \
                        (fontp f2 'font-object) (font-get e2 'neomacs-opened-fonts) (font-get f2 'neomacs-opened-fonts) \
                        (font-get e2 :file) (font-get e2 :full-name) \
                        (font-get f2 :file) (font-get f2 :full-name)))";
    assert_eq!(
        on_fresh_main(form).0,
        "(en (dev2 nil (rphf)) (1 2) nil nil en latin \"u\" (dev2 nil (rphf)) (1 2) (3 4) plain-sym Neo\\ Mono \"custom-ent-file\" \"custom-ent-full\" (3 4) t mutated-on-obj updated-on-entity 2 2 2 t ((14 . bogus)) ((14 . bogus)) \"spec-file\" \"spec-full\" \"spec-file\" \"spec-full\")"
    );
}

#[test]
fn host_font_entity_is_opaque_pseudovector_and_prints_without_extra_or_objlist() {
    crate::test_utils::init_test_tracing();
    let form = "(let* ((spec (font-spec :family \"Neo Mono\" :lang 'en)) \
                       (e1 (find-font spec)) \
                       (e2 (find-font spec)) \
                       (ht (make-hash-table :test 'equal)) \
                       (printed-before (prin1-to-string e1)) \
                       (eq-before (equal e1 e2)) \
                       (hash-eq-before (= (sxhash-equal e1) (sxhash-equal e2))) \
                       (_ (puthash e1 'hit ht)) \
                       (ht-hit (gethash e2 ht)) \
                       (_ (font-put e1 :custom 'v1)) \
                       (printed-after-extra (prin1-to-string e1)) \
                       (f14 (open-font e1 14)) \
                       (printed-after-open (prin1-to-string e1)) \
                       (eq-after-open (equal e1 e2))) \
                  (list (type-of e1) (fontp e1) (fontp e1 'font-entity) \
                        (fontp e1 'font-spec) (fontp e1 'font-object) \
                        (vectorp e1) (recordp e1) (arrayp e1) (sequencep e1) \
                        (font-get e1 :neomacs-entity-handle) \
                        (font-get e1 :neomacs-opened-fonts) \
                        eq-before hash-eq-before ht-hit eq-after-open \
                        printed-before \
                        (equal printed-before printed-after-extra) \
                        (equal printed-before printed-after-open) \
                        (fontp f14 'font-object)))";
    assert_eq!(
        on_fresh_main(form).0,
        "(font-entity t t nil nil nil nil nil nil nil nil t t hit nil \"#<font-entity neo-driver neo Neo\\\\ Mono nil iso10646-1 bold normal normal nil nil 100 0>\" t t t)"
    );
}

#[test]
fn reloaded_font_entity_without_handle_rehydrates_for_open_font_and_coverage() {
    crate::test_utils::init_test_tracing();
    use neovm_value::display_vocab::FontEntitySlot;
    use neovm_value::tagged::header::{FontEntityData, FontEntityInternal};

    let (mut ctx, _state) = hosted();
    // Simulate a pdump-reloaded `font-entity`: populated Lisp slots, cleared handle (`None`).
    let mut slots = [Value::NIL; FontEntitySlot::COUNT];
    slots[FontEntitySlot::Type.index()] = Value::symbol("neo-driver");
    slots[FontEntitySlot::Foundry.index()] = Value::symbol("neo");
    slots[FontEntitySlot::Family.index()] = Value::symbol("Neo Mono");
    slots[FontEntitySlot::Registry.index()] = Value::symbol("iso10646-1");
    slots[FontEntitySlot::Weight.index()] = Value::symbol("bold");
    slots[FontEntitySlot::Slant.index()] = Value::symbol("normal");
    slots[FontEntitySlot::Width.index()] = Value::symbol("normal");
    slots[FontEntitySlot::Spacing.index()] = Value::fixnum(100);
    slots[FontEntitySlot::Avgwidth.index()] = Value::fixnum(0);
    let reloaded =
        Value::make_font_entity(FontEntityData::new(slots, FontEntityInternal::default()));
    assert_eq!(
        reloaded.as_font_entity_data().unwrap().internal.handle(),
        None
    );
    ctx.obarray_mut()
        .set_symbol_value("reloaded-entity", reloaded);

    let out = eval(
        &mut ctx,
        "(let* ((cov (font-has-char-p reloaded-entity ?a)) \
                (opened (open-font reloaded-entity 14)) \
                (opened-again (open-font reloaded-entity 14))) \
           (list cov (fontp opened 'font-object) (eq opened opened-again)))",
    );
    assert_eq!(out, "(t t t)");
    assert!(
        reloaded
            .as_font_entity_data()
            .unwrap()
            .internal
            .handle()
            .is_some(),
        "handle must be lazily re-resolved and cached on the reloaded entity"
    );
    assert!(
        crate::emacs_core::font::font_name_value(&reloaded).is_some_and(|v| v.is_string()),
        "font_name_value must project an opaque font-entity to its XLFD string"
    );

    // A reloaded entity whose saved file metadata does not match the host's
    // resolved sibling face must NOT cache the mismatched handle.
    let mismatched = Value::make_font_entity(FontEntityData::new(
        slots,
        FontEntityInternal::new(
            None,
            Some(neovm_value::heap_types::LispString::from_utf8(
                "/nonexistent/other-face.ttf",
            )),
            None,
        ),
    ));
    ctx.obarray_mut()
        .set_symbol_value("mismatched-entity", mismatched);
    assert_eq!(
        eval(
            &mut ctx,
            "(list (font-has-char-p mismatched-entity ?a) (open-font mismatched-entity 14))"
        ),
        "(nil nil)"
    );
    assert_eq!(
        mismatched.as_font_entity_data().unwrap().internal.handle(),
        None,
        "mismatched face must leave the handle unset"
    );
}
