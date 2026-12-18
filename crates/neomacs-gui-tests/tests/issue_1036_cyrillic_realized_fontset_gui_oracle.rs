//! GH #1036: RealizedFontset two-phase charless lookup, `:script` preservation,
//! and GNU-faithful repertory policy (no `CHAR_CHARSET` promotion without an
//! explicit `charset` text property).
//!
//! Runs the same Elisp fixture against the attested GNU Emacs 31.1 oracle and
//! Neomacs under a private pinned Fontconfig catalog (`desktop_fonts()`), so
//! the test is host-independent and verifies exact family + font-file parity
//! across UTF-8, English, Russian, Cyrillic-ISO, Cyrillic-KOI8, and Bulgarian.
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
    let fonts_dir = neomacs_test_fonts::desktop_fonts().directory();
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
    let fixture = root
        .join("crates/neomacs-gui-tests/fixtures/issue-1036-cyrillic-realized-fontset-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        artifacts,
        GuiScenario::new("issue-1036-cyrillic-realized-fontset", fixture),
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
        Some("ISSUE1036-PASS"),
        "missing pass sentinel: {raw}"
    );
    lines[..lines.len() - 1].to_vec()
}

#[test]
fn issue_1036_cyrillic_uses_face_family_across_locales_matching_gnu_31_1() {
    let root = neomacs_infra::workspace_root();
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "GH #1036 oracle test requires the pinned GNU Emacs 31.1 oracle"
    );
    eprintln!("{}", oracle.stamp());

    let session_dir = neomacs_test_env::TestScratchDir::new("gui-issue-1036-x11-session").unwrap();
    let fc_conf = write_private_fontconfig(&session_dir);
    let x11 = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(session_dir.join("x11"))
        .unwrap();

    let gnu_dir = neomacs_test_env::TestScratchDir::new("gui-issue-1036-x11-gnu").unwrap();
    let gnu = run_fixture(
        &root,
        &gnu_dir,
        oracle.executable_path(),
        &fc_conf,
        x11.env(),
    );

    let neo_dir = neomacs_test_env::TestScratchDir::new("gui-issue-1036-x11-neo").unwrap();
    let actual = run_fixture(&root, &neo_dir, neo, &fc_conf, x11.env());

    // Verify GNU itself kept both default (Ubuntu Mono) and heading (Ubuntu)
    // Cyrillic characters on the face's own family in every locale.
    for lang in [
        "UTF-8",
        "English",
        "Russian",
        "Cyrillic-ISO",
        "Cyrillic-KOI8",
        "Bulgarian",
    ] {
        let def_prefix = format!("ISSUE1036 LANG={lang} DEFAULT ");
        let def_line = gnu
            .iter()
            .find(|line| line.starts_with(&def_prefix))
            .unwrap_or_else(|| panic!("missing `{def_prefix}` in {gnu:#?}"));
        assert!(
            def_line.contains("same=t") && def_line.contains("UbuntuMono[wght].ttf"),
            "expected GNU default face to stay on Ubuntu Mono for {lang}: {def_line}"
        );

        let hd_prefix = format!("ISSUE1036 LANG={lang} HEADING ");
        let hd_line = gnu
            .iter()
            .find(|line| line.starts_with(&hd_prefix))
            .unwrap_or_else(|| panic!("missing `{hd_prefix}` in {gnu:#?}"));
        assert!(
            hd_line.contains("same=t") && hd_line.contains("Ubuntu[wdth,wght].ttf"),
            "expected GNU heading face to stay on Ubuntu for {lang}: {hd_line}"
        );
    }

    let override_line = gnu
        .iter()
        .find(|line| line.starts_with("ISSUE1036 OVERRIDE "))
        .expect("missing OVERRIDE line");
    assert!(
        override_line.contains("DejaVuSans.ttf"),
        "expected explicit prepend override to pick DejaVu Sans in GNU: {override_line}"
    );

    assert_eq!(
        actual, gnu,
        "Neomacs diverged from attested GNU Emacs 31.1 on GH #1036"
    );
}
