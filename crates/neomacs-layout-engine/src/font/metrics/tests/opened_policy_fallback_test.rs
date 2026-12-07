//! The public opened-font operation can use an exact file outside its catalog
//! when its native policy provider is unavailable. This exercises that backend
//! contract, not a claim that the default Fontconfig backend misses such files.
use super::*;
use crate::font::fontconfig::test_config::TestFontconfig;
use crate::font::probe::{DeviceFaceCache, ExactDeviceFontRequest};
use crate::font_backend::{
    FontBackend, FontCandidate, FontCandidateQuery, FontFamilyName, FontSelectionSize,
};
use freetype::face::LoadFlag;
use neomacs_display_protocol::geometry::DeviceScale;
use neomacs_font_materializer::fontconfig::{FontconfigContext, PolicyLookup};
use neomacs_font_materializer::{GlyphTextExtents, GlyphTextMetrics};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const CHILD: &str = "NEOMACS_OPENED_POLICY_FALLBACK_CHILD";
const TEST: &str = "font::metrics::opened_policy_fallback_tests::opened_font_policy_absence_uses_exact_system_policy_without_substitution";
const CHARACTERS: &[u32] = &['x' as u32, ' ' as u32, 'α' as u32, '中' as u32, 0x110000];

/// Only Command's child environment changes. The parent owns these files until
/// the child exits, and the child initializes Fontconfig after process startup.
struct SystemPolicyFixture(PathBuf);

impl SystemPolicyFixture {
    fn new() -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "neomacs-opened-policy-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let fixture = Self(root);
        let fonts = fixture.0.join("fonts");
        let cache = fixture.0.join("cache");
        std::fs::create_dir(&fonts).unwrap();
        std::fs::create_dir(&cache).unwrap();
        // A is the only enumerated system face. Exact B remains outside this
        // directory; FcFreeTypeQuery can still inspect B's selected face.
        std::fs::copy(
            neomacs_test_fonts::free_serif(),
            fonts.join("catalog-a.ttf"),
        )
        .unwrap();
        let xml = format!(
            "<fontconfig><dir>{}</dir><cachedir>{}</cachedir>{}</fontconfig>",
            xml_text(&fonts),
            xml_text(&cache),
            grayscale_rules("hintslight")
        );
        std::fs::write(fixture.0.join("fonts.conf"), xml).unwrap();
        fixture
    }
}

impl Drop for SystemPolicyFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn xml_text(path: &Path) -> String {
    path.to_str()
        .unwrap()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn grayscale_rules(hintstyle: &str) -> String {
    // Set both stages so this policy cannot inherit host defaults or intrinsic
    // matched-font autohint/synthesis properties.
    ["pattern", "font"].into_iter().map(|target| format!(
        "<match target=\"{target}\"><edit name=\"hintstyle\" mode=\"assign\"><const>{hintstyle}</const></edit><edit name=\"hinting\" mode=\"assign\"><bool>true</bool></edit><edit name=\"antialias\" mode=\"assign\"><bool>true</bool></edit><edit name=\"rgba\" mode=\"assign\"><const>none</const></edit><edit name=\"autohint\" mode=\"assign\"><bool>false</bool></edit><edit name=\"embolden\" mode=\"assign\"><bool>false</bool></edit></match>"
    )).collect()
}

#[derive(Default)]
struct Queries {
    selection: AtomicUsize,
    policy: AtomicUsize,
}

enum NativePolicy {
    Unavailable,
    Config(TestFontconfig),
}

/// Selection is a real catalog containing A, while the explicitly absent
/// provider models a backend that cannot supply native realization policy.
/// No successful metrics or render options are mocked.
struct PolicyBackend {
    catalog: test_catalog::TestFontCatalog,
    policy: NativePolicy,
    queries: Arc<Queries>,
}

impl FontBackend for PolicyBackend {
    fn test_catalog(&self) -> test_catalog::TestFontCatalogSource {
        test_catalog::TestFontCatalogSource::Fixture(self.catalog.clone())
    }

    fn kind(&self) -> neomacs_display_protocol::font::FontBackendKind {
        self.catalog.kind()
    }

    fn list_families(&self) -> Vec<FontFamilyName> {
        self.queries.selection.fetch_add(1, Ordering::Relaxed);
        self.catalog.list_families()
    }

    fn resolve_family(&self, family: &str) -> String {
        self.queries.selection.fetch_add(1, Ordering::Relaxed);
        self.catalog.resolve_family(family)
    }

    fn family_prefers_monospace(&self, family: &str) -> bool {
        self.queries.selection.fetch_add(1, Ordering::Relaxed);
        self.catalog.family_prefers_monospace(family)
    }

    fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate> {
        self.queries.selection.fetch_add(1, Ordering::Relaxed);
        self.catalog.list_candidates(query)
    }

    fn render_policy(
        &self,
        file: &str,
        selector: u32,
        size: f32,
        weight: Option<f32>,
    ) -> PolicyLookup {
        self.queries.policy.fetch_add(1, Ordering::Relaxed);
        match &self.policy {
            NativePolicy::Unavailable => PolicyLookup::Unavailable,
            NativePolicy::Config(config) => config.render_policy(file, selector, size, weight),
        }
    }

    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange {
        crate::font::catalog::FontCatalogChange::Unchanged
    }

    fn advance_catalog_generation(&mut self) {}
}

fn service(
    catalog: &test_catalog::TestFontCatalog,
    policy: NativePolicy,
) -> (FontMetricsService, Arc<Queries>) {
    let queries = Arc::new(Queries::default());
    let backend = PolicyBackend {
        catalog: catalog.clone(),
        policy,
        queries: queries.clone(),
    };
    let service = FontMetricsService::from_font_system_and_resolver(
        catalog.font_system(),
        crate::font::resolver::FontResolver::new(Box::new(backend)),
    );
    queries.selection.store(0, Ordering::Relaxed);
    (service, queries)
}

fn isolated_policy(file: &Path, rules: &str) -> TestFontconfig {
    let family = FontFamilyName::new("FreeSerif").unwrap();
    TestFontconfig::with_pattern_rules(&[file.to_path_buf()], &family, &family, &family, rules)
        .unwrap()
}

fn desktop(
    service: &mut FontMetricsService,
    hinting: neomacs_display_protocol::DesktopFontHinting,
) {
    use neomacs_display_protocol::{
        DesktopFontAntialias, DesktopFontRenderOptions, GraphicalBackend,
    };
    let display = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::Wayland);
    display.observe_font_render_options(DesktopFontRenderOptions {
        antialias: DesktopFontAntialias::Grayscale,
        hinting,
        ..Default::default()
    });
    service.set_display_identity(display);
}

/// Independent same-build FT face: the explicitly specified target does not
/// come from the production option resolver or its metrics helper. Integer
/// 26.6 bounds preserve signed ink, including empty and zero-advance glyphs.
fn reference(file: &Path, characters: &[u32], target: LoadFlag) -> Vec<Option<GlyphTextMetrics>> {
    let library = freetype::Library::init().unwrap();
    let face = library.new_face(file, 0).unwrap();
    face.set_pixel_sizes(16, 16).unwrap();
    let ceil = |value: i64, denominator: i64| -(-value).div_euclid(denominator);
    characters
        .iter()
        .map(|&character| {
            let ch = char::from_u32(character)?;
            let code = face.get_char_index(ch as usize)?;
            face.load_glyph(code, target).unwrap();
            let slot = face.glyph();
            let ink = slot.metrics();
            let left = ink.horiBearingX as i64;
            let top = ink.horiBearingY as i64;
            Some(GlyphTextMetrics {
                code,
                extents: GlyphTextExtents {
                    advance_px: (slot.advance().x as f64 / 64.0).round() as f32,
                    lbearing_px: left.div_euclid(64) as f32,
                    rbearing_px: ceil(left + ink.width as i64, 64) as f32,
                    ascent_px: ceil(4 * top - 1, 256) as f32,
                    descent_px: ceil(ink.height as i64 - top, 64) as f32,
                },
            })
        })
        .collect()
}

#[test]
fn opened_font_policy_absence_uses_exact_system_policy_without_substitution() {
    if std::env::var_os(CHILD).is_none() {
        let fixture = SystemPolicyFixture::new();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--test-threads=1", "--nocapture"])
            .env(CHILD, "1")
            .env("FONTCONFIG_FILE", fixture.0.join("fonts.conf"))
            .env("FONTCONFIG_PATH", &fixture.0)
            .output()
            .expect("isolated Fontconfig child");
        assert!(
            output.status.success(),
            "isolated policy regression failed: {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "the exact child filter must execute this test"
        );
        return;
    }

    let a = neomacs_test_fonts::free_serif();
    let b = neomacs_test_fonts::dejavu_2_37().mono_regular();
    assert_ne!(a.canonicalize().unwrap(), b.canonicalize().unwrap());
    let catalog = test_catalog::TestFontCatalog::from_files(&[a]).unwrap();
    let identity = ResolvedFontIdentity::from_file(b.to_str().unwrap(), 0, None);
    let original_identity = identity.clone();
    let size = FontSelectionSize::new(16.0, DeviceScale::ONE);
    let system = FontconfigContext::system().expect("private nonempty system configuration");
    let system_options = system
        .options_for_file_with_weight(b, 0, 16.0, None)
        .expect("real system policy for exact B outside its catalog");
    assert_eq!(
        system_options.metrics_load_flags().bits(),
        LoadFlag::TARGET_LIGHT.bits()
    );
    let expected = reference(b, CHARACTERS, LoadFlag::TARGET_LIGHT);
    let full_expected = reference(b, CHARACTERS, LoadFlag::TARGET_NORMAL);
    assert_ne!(
        expected, full_expected,
        "the fixture must distinguish hinting targets"
    );
    assert_ne!(
        expected,
        reference(a, CHARACTERS, LoadFlag::TARGET_LIGHT),
        "substituting catalog A must change the measured vector"
    );
    let x = expected[0].expect("B's x glyph");
    // Existing attested #938 DejaVu Sans Mono 16px x, not a new GNU claim.
    assert_eq!(x.code, 91);
    assert_eq!(x.extents.advance_px, 10.0);
    assert_eq!(x.extents.lbearing_px, 0.0);
    assert_eq!(x.extents.rbearing_px, 10.0);
    assert_eq!(x.extents.ascent_px, 9.0);
    assert_eq!(x.extents.descent_px, 0.0);
    assert!(expected[1].is_some(), "space is present without ink");
    assert!(expected[2].is_some(), "B covers alpha");
    assert!(expected[3].is_none(), "B has no CJK fallback");
    assert!(expected[4].is_none(), "invalid Unicode stays missing");

    // Prove that the real lower path can resolve system policy and open B.
    // Its cache is deliberately separate from the public service's cache.
    let request = ExactDeviceFontRequest::new(&identity, size).unwrap();
    let mut lower = DeviceFaceCache::default();
    assert_eq!(
        lower
            .glyph_text_metrics(&request, CHARACTERS, DeviceScale::ONE)
            .unwrap(),
        expected
    );

    // An available authoritative policy wins over the different system target.
    let full = isolated_policy(a, &grayscale_rules("hintfull"));
    let (mut selected, selected_queries) = service(&catalog, NativePolicy::Config(full));
    assert_eq!(
        selected
            .native_render_options(&identity, size)
            .unwrap()
            .metrics_load_flags()
            .bits(),
        LoadFlag::TARGET_NORMAL.bits()
    );
    assert_eq!(
        selected
            .font_glyph_metrics_in_identity(&identity, 16.0, CHARACTERS)
            .unwrap(),
        full_expected
    );
    assert_eq!(selected_queries.selection.load(Ordering::Relaxed), 0);

    desktop(
        &mut selected,
        neomacs_display_protocol::DesktopFontHinting::Slight,
    );
    let applied = crate::font::resolver::desktop_policy_applications();
    assert_eq!(
        selected
            .font_glyph_metrics_in_identity(&identity, 16.0, CHARACTERS)
            .unwrap(),
        expected
    );
    assert_eq!(
        crate::font::resolver::desktop_policy_applications() - applied,
        1,
        "native policy receives desktop overrides exactly once"
    );

    // A genuine native-authority refusal must not become a successful system
    // retry. This mirrors the existing materializer embolden refusal fixture.
    let refused = isolated_policy(
        a,
        "<match target=\"pattern\"><edit name=\"embolden\" mode=\"assign\"><bool>true</bool></edit></match>",
    );
    assert!(
        refused
            .render_options(b.to_str().unwrap(), 0, 16.0, None)
            .is_none()
    );
    let (mut refusal, refusal_queries) = service(&catalog, NativePolicy::Config(refused));
    desktop(
        &mut refusal,
        neomacs_display_protocol::DesktopFontHinting::Full,
    );
    let applied = crate::font::resolver::desktop_policy_applications();
    assert!(
        refusal
            .font_glyph_metrics_in_identity(&identity, 16.0, CHARACTERS)
            .is_err(),
        "system success cannot erase an authoritative synthesis refusal"
    );
    assert_eq!(
        crate::font::resolver::desktop_policy_applications() - applied,
        0,
        "a native refusal never reaches desktop overrides or fallback"
    );
    assert_eq!(refusal_queries.selection.load(Ordering::Relaxed), 0);

    let (mut service, queries) = service(&catalog, NativePolicy::Unavailable);
    assert!(
        service
            .font_resolver
            .observe_exact_font(&identity, "")
            .is_none(),
        "B is absent from the actual selection catalog"
    );
    queries.selection.store(0, Ordering::Relaxed);
    assert!(service.native_render_options(&identity, size).is_none());
    assert!(
        queries.policy.load(Ordering::Relaxed) > 0,
        "the explicit provider absence must really be observed"
    );
    let before = crate::font::probe::exact_face_opens();
    eprintln!(
        "D controls passed: native policy unavailable; real system LIGHT policy and exact B FreeType metrics usable; native refusal preserved"
    );
    let actual = service
        .font_glyph_metrics_in_identity(&identity, 16.0, CHARACTERS)
        .expect("eligible native policy absence must use exact system policy");
    assert_eq!(
        actual, expected,
        "all glyph codes and signed extents belong to B"
    );
    assert_eq!(
        identity, original_identity,
        "exact asset and selector stay unchanged"
    );
    assert_eq!(
        queries.selection.load(Ordering::Relaxed),
        0,
        "the public operation must never select a substitute family"
    );
    assert_eq!(crate::font::probe::exact_face_opens() - before, 1);
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, CHARACTERS)
            .unwrap(),
        expected
    );
    service
        .font_glyph_metrics_in_identity(&identity, 16.0, &['β' as u32, 'γ' as u32])
        .unwrap();
    service.set_device_scale(DeviceScale::new(2.0).unwrap());
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, CHARACTERS)
            .unwrap(),
        expected
    );
    assert_eq!(
        crate::font::probe::exact_face_opens() - before,
        1,
        "repeated batches, fresh characters and layout scale reuse one sized face"
    );
    service.clear_local_caches();
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, CHARACTERS)
            .unwrap(),
        expected
    );
    assert_eq!(crate::font::probe::exact_face_opens() - before, 2);
    assert_eq!(queries.selection.load(Ordering::Relaxed), 0);

    desktop(
        &mut service,
        neomacs_display_protocol::DesktopFontHinting::Full,
    );
    let applied = crate::font::resolver::desktop_policy_applications();
    assert_eq!(
        service
            .font_glyph_metrics_in_identity(&identity, 16.0, CHARACTERS)
            .unwrap(),
        full_expected
    );
    assert_eq!(
        crate::font::resolver::desktop_policy_applications() - applied,
        1,
        "system fallback receives desktop overrides exactly once"
    );
    assert_eq!(queries.selection.load(Ordering::Relaxed), 0);
}
