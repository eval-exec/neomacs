//! GH #964: GNU `reorder_font_vector` (`font_match_p` ASCII-font exemption) when
//! `use-default-font-for-symbols` is `nil`, plus HiDPI `font-at` `device_scale`
//! synchronization so `font-at` opens the exact same strike as layout.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions, GuiScenario,
    GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn run_fixture(
    backend: GuiBackend,
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: PathBuf,
    session_env: &[(String, String)],
    extra_env: &[(&str, &str)],
) -> Vec<String> {
    let fixture =
        root.join("crates/neomacs-gui-tests/fixtures/issue-964-fontset-reorder-oracle.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        artifacts,
        GuiScenario::new("issue-964-fontset-reorder", fixture),
    )
    .with_program(binary)
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("RUST_LOG", "error")
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.display().to_string(),
    );
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    for &(key, value) in extra_env {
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
    assert!(
        !output.timed_out,
        "timeout on {}: {files:?}",
        backend.slug()
    );
    assert_eq!(
        output.exit_code,
        Some(0),
        "non-zero exit on {}: stderr={}",
        backend.slug(),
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
        Some("ISSUE964-PASS"),
        "missing pass sentinel on {}: {raw}",
        backend.slug()
    );
    lines[..lines.len() - 1].to_vec()
}

fn find_line<'a>(lines: &'a [String], prefix: &str) -> &'a str {
    lines
        .iter()
        .find(|line| line.starts_with(prefix))
        .map(String::as_str)
        .unwrap_or_else(|| panic!("missing `{prefix}` in {lines:#?}"))
}

#[test]
fn issue_964_fontset_reorder_and_font_at_match_gnu_at_scale_1() {
    let root = neomacs_infra::workspace_root();
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "GH #964 oracle test requires the pinned GNU Emacs 31.1 oracle"
    );
    eprintln!("{}", oracle.stamp());

    let session_dir = neomacs_test_env::TestScratchDir::new("gui-issue-964-x11-session").unwrap();
    let x11 = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(session_dir.join("x11"))
        .unwrap();

    let gnu_dir = neomacs_test_env::TestScratchDir::new("gui-issue-964-x11-gnu").unwrap();
    let gnu = run_fixture(
        GuiBackend::LinuxX11,
        &root,
        &gnu_dir,
        oracle.executable_path(),
        x11.env(),
        &[],
    );

    let neo_dir = neomacs_test_env::TestScratchDir::new("gui-issue-964-x11-neo").unwrap();
    let actual = run_fixture(GuiBackend::LinuxX11, &root, &neo_dir, neo, x11.env(), &[]);

    // Confirm GNU itself actually resolved ▶ to DejaVu Sans Mono with equal
    // width to space and kept Misc-Fixed for the explicit user override.
    assert!(
        find_line(&gnu, "ISSUE964 DEFAULT ").contains("pw-eq=t pos-aligned=t cw-eq=t"),
        "unexpected GNU default metrics: {gnu:#?}"
    );
    assert!(
        find_line(&gnu, "ISSUE964 DEFAULT-FONT-AT ").contains("DejaVu Sans Mono"),
        "expected GNU to pick DejaVu Sans Mono: {gnu:#?}"
    );
    assert!(
        find_line(&gnu, "ISSUE964 USER-OVERRIDE-FIXED ").contains("Fixed"),
        "expected GNU explicit override to pick Fixed: {gnu:#?}"
    );

    assert_eq!(
        actual, gnu,
        "Neomacs diverged from attested GNU Emacs 31.1 on GH #964 at scale 1"
    );
}

#[test]
fn issue_964_fontset_reorder_and_hidpi_font_at_at_fractional_scale_1_75() {
    let root = neomacs_infra::workspace_root();
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "GH #964 fractional-scale oracle test requires the pinned GNU Emacs 31.1 oracle"
    );
    eprintln!("{}", oracle.stamp());

    // Reference GNU output on X11 (for fontset-tri and font selection contract).
    let x11_dir = neomacs_test_env::TestScratchDir::new("gui-issue-964-175-x11").unwrap();
    let x11 = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(x11_dir.join("x11"))
        .unwrap();
    let gnu_dir = neomacs_test_env::TestScratchDir::new("gui-issue-964-175-gnu").unwrap();
    let gnu = run_fixture(
        GuiBackend::LinuxX11,
        &root,
        &gnu_dir,
        oracle.executable_path(),
        x11.env(),
        &[],
    );

    // Headless Sway at fractional scale 1.75 reproduces the reporter's exact
    // HiDPI environment (`scale=1.75`).
    let sway_dir = neomacs_test_env::TestScratchDir::new("gui-issue-964-175-sway").unwrap();
    let sway = neomacs_infra::display::start_sway(
        &sway_dir.join("sway"),
        "output * resolution 1920x1080 scale 1.75\nxwayland disable\nseat seat0 fallback true\ndefault_border none\n",
    )
    .expect("start headless sway at scale 1.75");

    let neo_dir = neomacs_test_env::TestScratchDir::new("gui-issue-964-175-neo").unwrap();
    let actual = run_fixture(
        GuiBackend::LinuxWayland,
        &root,
        &neo_dir,
        neo,
        sway.env(),
        &[
            ("ISSUE964_CHECK_HIDPI_FIXED", "1"),
            ("ISSUE964_WAIT_SCALE", "1.75"),
        ],
    );

    // 1. Verify we genuinely ran at fractional scale 1.75.
    assert_eq!(
        find_line(&actual, "ISSUE964 SCALE="),
        "ISSUE964 SCALE=1.75",
        "expected Sway fractional scale 1.75: {actual:#?}"
    );
    // 2. Primary fix: ▶ resolves to DejaVu Sans Mono with pw-tri == pw-sp == cw
    //    and pos2 aligned with pos9, matching GNU's fontset-tri and family.
    assert_eq!(
        find_line(&actual, "ISSUE964 DEFAULT "),
        find_line(&gnu, "ISSUE964 DEFAULT "),
        "default metrics invariants must match GNU at scale 1.75:\n  gnu: {gnu:#?}\n  neo: {actual:#?}"
    );
    assert_eq!(
        find_line(&actual, "ISSUE964 DEFAULT-FONTSET "),
        find_line(&gnu, "ISSUE964 DEFAULT-FONTSET "),
        "fontset-font definition order must match GNU"
    );
    assert!(
        find_line(&actual, "ISSUE964 DEFAULT-FONT-AT ").contains("DejaVu Sans Mono"),
        "expected DejaVu Sans Mono at scale 1.75: {actual:#?}"
    );
    // 3. Secondary fix (Neomacs-only HiDPI consistency invariant — GNU's oracle
    //    above runs at scale 1 on X11, so fractional HiDPI strike selection is
    //    UNATTESTED against GNU): when an explicit user fontset rule forces
    //    bitmap Misc-Fixed at scale 1.75, `font-at` must sync `device_scale`
    //    and open the same HiDPI strike as layout (10x20.pcf.gz scaled by
    //    1/1.75 => size=11, avg-width=6 == pw=6), NOT the 1.0x 7x13.pcf.gz
    //    strike (size=13-14, avg-width=7 != pw=6).
    let hidpi_fixed = find_line(&actual, "ISSUE964 HIDPI-FIXED ");
    assert!(
        hidpi_fixed.contains("pw-matches-font-at=t"),
        "at scale 1.75, `font-at` advance must match layout `string-pixel-width`: {hidpi_fixed}"
    );
    let size_token = hidpi_fixed
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("size="))
        .expect("size= token in HIDPI-FIXED line");
    let reported_size: i64 = size_token
        .parse()
        .unwrap_or_else(|_| panic!("expected integer size in {hidpi_fixed}"));
    assert_eq!(
        reported_size, 11,
        "at scale 1.75, `font-at` must sync device_scale and open the 10x20 HiDPI strike (logical size 11px, not 1.0x 13-14px): {hidpi_fixed}"
    );
}
