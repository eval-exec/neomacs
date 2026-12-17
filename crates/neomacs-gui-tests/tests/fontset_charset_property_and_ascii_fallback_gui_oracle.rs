//! Follow-up GNU Emacs 31.1 parity oracle tests:
//!
//! 1. Explicit `charset` text/overlay property forwarding and
//!    `font-encoding-charset-alist` remapping (`src/fontset.c:984-1003,
//!    1050-1065`) across `font-at` (buffer & string) and `internal-char-font`.
//! 2. Unavailable-family ASCII face realization prefers `DEFAULT_ENCODING`
//!    (`iso8859-1`) before unconstrained `ascii-0` inside each `(family,
//!    foundry)` pair (`src/font.c:3230-3236, 3347-3376`), skipping non-Latin1
//!    fonts (e.g. `Noto Sans Arabic`, foundry `GOOG`) in favor of Latin1 fonts
//!    (`Noto Sans Mono`, foundry `GOOG`).
#![cfg(target_os = "linux")]
#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use neomacs_gui_tests::{
    DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions, GuiScenario,
    GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn escape_xml_text(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn write_private_fontconfig(dir: &Path) -> PathBuf {
    let fonts_dir = dir.join("fonts");
    fs::create_dir_all(&fonts_dir).unwrap();
    let dejavu = neomacs_test_fonts::dejavu_2_37();
    for (name, src) in [
        ("DejaVuSansMono.ttf", dejavu.mono_regular()),
        ("DejaVuSans.ttf", dejavu.sans_regular()),
        (
            "NotoSansArabic-variable.ttf",
            neomacs_test_fonts::noto_sans_arabic_variable(),
        ),
        (
            "NotoSansMono-variable.ttf",
            neomacs_test_fonts::noto_sans_mono_variable(),
        ),
    ] {
        fs::copy(src, fonts_dir.join(name)).unwrap();
    }
    let cache_dir = dir.join("fc-cache");
    fs::create_dir_all(&cache_dir).unwrap();
    let conf = dir.join("fonts.conf");
    let fonts_xml = escape_xml_text(&fonts_dir.display().to_string());
    let cache_xml = escape_xml_text(&cache_dir.display().to_string());
    fs::write(
        &conf,
        format!(
            concat!(
                "<?xml version=\"1.0\"?>\n",
                "<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n",
                "<fontconfig>\n",
                "  <dir>{}</dir>\n",
                "  <cachedir>{}</cachedir>\n",
                "  <alias><family>monospace</family><prefer><family>DejaVu Sans Mono</family></prefer></alias>\n",
                "  <alias><family>sans-serif</family><prefer><family>DejaVu Sans</family></prefer></alias>\n",
                "</fontconfig>\n"
            ),
            fonts_xml, cache_xml
        ),
    )
    .unwrap();
    conf
}

fn run_fixture(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    fontconfig_file: &Path,
    session_env: &[(String, String)],
) -> Vec<String> {
    let fixture = root.join(
        "crates/neomacs-gui-tests/fixtures/fontset-charset-property-and-ascii-fallback-oracle.el",
    );
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        artifacts,
        GuiScenario::new("fontset-charset-property-and-ascii-fallback", fixture),
    )
    .with_program(binary)
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("RUST_LOG", "error")
    .with_env("FONTCONFIG_FILE", fontconfig_file.display().to_string())
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.display().to_string(),
    );
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let files: GuiArtifactSet = plan.write_manifest().unwrap();
    let output = ProcessGuiCommandRunner
        .run(
            &plan.command_spec(),
            &files,
            &GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    assert!(!output.timed_out, "timeout: {files:?}");
    assert_eq!(
        output.exit_code,
        Some(0),
        "non-zero exit: stderr={}",
        output.stderr
    );
    let raw = fs::read_to_string(&result_path).expect("fixture wrote result file");
    let lines: Vec<String> = raw
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(
        lines.last().map(String::as_str),
        Some("FOLLOWUPS-PASS"),
        "missing pass sentinel: {raw}"
    );
    lines[..lines.len() - 1].to_vec()
}

#[test]
fn fontset_charset_property_and_ascii_fallback_match_gnu_31_1() {
    let root = neomacs_infra::workspace_root();
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "charset-property / ASCII-fallback oracle test requires the pinned GNU Emacs 31.1 oracle"
    );
    eprintln!("{}", oracle.stamp());

    let session_dir =
        neomacs_test_env::TestScratchDir::new("gui-fontset-followups-x11-session").unwrap();
    let fc_conf = write_private_fontconfig(&session_dir);
    let x11 = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(session_dir.join("x11"))
        .unwrap();

    let gnu_dir = neomacs_test_env::TestScratchDir::new("gui-fontset-followups-x11-gnu").unwrap();
    let gnu = run_fixture(
        &root,
        &gnu_dir,
        oracle.executable_path(),
        &fc_conf,
        x11.env(),
    );

    let neo_dir = neomacs_test_env::TestScratchDir::new("gui-fontset-followups-x11-neo").unwrap();
    let actual = run_fixture(&root, &neo_dir, neo, &fc_conf, x11.env());

    // Sanity-check GNU oracle expectations so the fixture truly exercises both
    // seams rather than degenerating to identical fonts.
    let find_line = |prefix: &str| {
        gnu.iter()
            .find(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing `{prefix}` in {gnu:#?}"))
    };
    assert!(
        find_line("CHARSET BUF-PLAIN ").contains("DejaVuSansMono.ttf"),
        "plain buffer char must stay on DejaVu Sans Mono: {gnu:#?}"
    );
    for promoted in [
        "CHARSET BUF-ISO8859-5 ",
        "CHARSET BUF-ALIST-MAP ",
        "CHARSET BUF-OVERLAY ",
        "CHARSET BUF-CONS-PRIO-OVERLAY ",
        "CHARSET BUF-CAT-TEXTPROP ",
        "CHARSET BUF-CAT-OVERLAY ",
        "CHARSET STR-ISO8859-5 ",
        "CHARSET STR-ALIST-MAP ",
        "CHARSET STR-CAT ",
    ] {
        let line = find_line(promoted);
        assert!(
            line.contains("DejaVuSans.ttf") && !line.contains("DejaVuSansMono.ttf"),
            "expected GNU `{promoted}` to promote iso8859-5 DejaVu Sans: {line}"
        );
    }
    for unchanged in [
        "CHARSET BUF-INVALID ",
        "CHARSET STR-PLAIN ",
        "CHARSET STR-INVALID ",
    ] {
        let line = find_line(unchanged);
        assert!(
            line.contains("DejaVuSansMono.ttf"),
            "expected GNU `{unchanged}` to stay on DejaVu Sans Mono: {line}"
        );
    }
    for lang in ["UTF-8", "Russian"] {
        let line = find_line(&format!("ASCII-FALLBACK LANG={lang} "));
        assert!(
            line.contains("NotoSansMono-variable.ttf") && !line.contains("NotoSansArabic"),
            "expected GNU missing-family GOOG fallback to skip Noto Sans Arabic and pick Noto Sans Mono: {line}"
        );
    }
    let parse_size = |prefix: &str| -> (i32, i32) {
        let line = find_line(prefix);
        let pair = line
            .split("size=(")
            .nth(1)
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap_or_else(|| panic!("malformed size in `{line}`"));
        let (w, h) = pair
            .split_once(" . ")
            .unwrap_or_else(|| panic!("malformed cons in `{line}`"));
        (w.parse().unwrap(), h.parse().unwrap())
    };
    let (plain_w, plain_h) = parse_size("REDISPLAY-CHARSET PLAIN ");
    let (plain_disp_w, plain_disp_h) =
        parse_size("REDISPLAY-CHARSET PLAIN-DISPLAY-ON-CHARSET-ANCHOR ");
    assert_eq!(
        (plain_disp_w, plain_disp_h),
        (plain_w, plain_h),
        "GNU plain display replacement string must not inherit anchor charset: {gnu:#?}"
    );
    for tall in [
        "REDISPLAY-CHARSET MIXED-TEXTPROP ",
        "REDISPLAY-CHARSET MIXED-ALIST ",
        "REDISPLAY-CHARSET MIXED-OVERLAY ",
        "REDISPLAY-CHARSET MIXED-CATEGORY ",
        "REDISPLAY-CHARSET BEFORE-STRING-CHARSET ",
        "REDISPLAY-CHARSET CHARSET-DISPLAY-ON-PLAIN-ANCHOR ",
        "REDISPLAY-STR-INDIRECT BEFORE-STR-CAT-CHARSET ",
        "REDISPLAY-STR-INDIRECT DISPLAY-STR-CAT-CHARSET ",
        "REDISPLAY-STR-INDIRECT DISPLAY-STR-ALIAS-CHARSET ",
        "REDISPLAY-STR-INDIRECT DISPLAY-STR-DEFAULT-ON-PLAIN ",
        "REDISPLAY-STR-INDIRECT DISPLAY-STR-CAT-FACE ",
        "REDISPLAY-STR-INDIRECT DISPLAY-STR-ALIAS-FACE ",
    ] {
        let (w, h) = parse_size(tall);
        assert!(
            h > plain_h + 6 && w > plain_w,
            "expected GNU `{tall}` to expand live redisplay metrics (plain=({plain_w}, {plain_h}), got=({w}, {h}))"
        );
    }
    assert_eq!(
        parse_size("REDISPLAY-STR-INDIRECT DISPLAY-STR-NIL-OVERRIDES-DEFAULT "),
        (plain_w, plain_h),
        "GNU explicit direct nil charset on display string must shadow default-text-properties: {gnu:#?}"
    );

    assert_eq!(
        actual, gnu,
        "Neomacs diverged from attested GNU Emacs 31.1 on charset-property / ASCII-fallback parity"
    );
}
