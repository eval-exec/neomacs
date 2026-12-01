//! S3b.1 class 1a: a Green worker's font catalog queries reach the display
//! host's catalog. GNU answers `font-family-list`, `font-get-system-font`
//! and `clear-font-cache` on any thread (font.c, xsettings.c: no thread
//! test); before class 1a a worker had no catalog and answered nil.

use crate::emacs_core::display_host::{AvailableFontFamilyName, SystemFontName, SystemFontRole};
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
    policy: RefCell<Option<neovm_eval::emacs_core::eval::SymbolFontPolicyInputs>>,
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
        _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_clipboard_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn clipboard_text(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn primary_selection_text(&mut self) -> Result<Option<String>, String> {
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
    ) -> Result<Option<neovm_eval::emacs_core::eval::FontOtfCapability>, String> {
        Ok((file == "/fonts/neo-mono.ttf").then(|| {
            neovm_eval::emacs_core::eval::FontOtfCapability {
                gsub: vec![("latn".to_owned(), vec![(None, vec!["liga".to_owned()])])],
                gpos: vec![(
                    "latn".to_owned(),
                    vec![(Some("TRK ".to_owned()), vec!["kern".to_owned()])],
                )],
            }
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
        use neomacs_display_protocol::font::{
            FontFileAsset, FontOutlineAsset, FontReplay, FontSlantKind, ResolvedFont,
            ResolvedFontId, ResolvedFontIdentity,
        };
        if query.character.code() != u32::from('a') {
            return Ok(None);
        }
        let asset = FontFileAsset::new("/fonts/neo-mono.ttf", 0).expect("asset");
        Ok(Some(neovm_eval::emacs_core::eval::ResolvedFontMatch {
            font: neovm_eval::emacs_core::eval::ResolvedOpenedFont {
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
                    pixel_size: 13.0,
                    ascent_px: 10.5,
                    descent_px: 2.5,
                    space_advance_px: 7.0,
                    glyph_advance: Default::default(),
                    spacing: Some(100),
                },
                foundry: Some(LispString::new("neo".to_owned(), false)),
                slant: neovm_value::display_vocab::FontSlant::from_gnu_numeric(100).unwrap(),
                metrics: neovm_eval::emacs_core::eval::FontPxProbeResult {
                    pixel_size: 13,
                    height: 16,
                    ascent: 12,
                    descent: 4,
                    max_width: 9,
                    space_width: 7,
                    average_width: 7,
                },
                capability: None,
            },
            glyph_code: Some(68),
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
        if wanted.as_deref() != Some(b"Neo Mono".as_slice()) {
            return Ok(None);
        }
        Ok(Some(neovm_eval::emacs_core::eval::ResolvedFontSpecMatch {
            coverage_handle: neovm_value::display_vocab::FontEntityHandle::new(3),
            family: LispString::new("Neo Mono".to_owned(), false),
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
        }))
    }
}

/// A hosted Green World with the catalog host (cut-4b activation).
fn hosted() -> (Context, Rc<Catalog>) {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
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

const QUERIES: &str = "(list (font-family-list) (font-get-system-font) \
                             (font-get-system-normal-font))";

#[test]
fn a_worker_reads_the_font_catalog_like_main() {
    let (mut ev, _state) = hosted();
    let on_main = eval(&mut ev, QUERIES);
    assert_eq!(on_main, "((\"Neo Mono\" \"Neo Sans\") \"Neo Mono 11\" nil)");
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
