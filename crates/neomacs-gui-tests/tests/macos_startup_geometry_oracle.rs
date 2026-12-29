//! macOS initial GUI frame startup geometry and scroll-bar width contract
//! against GNU Emacs 31.1 (`macos-ns`).
//!
//! GNU Emacs `src/nsfns.m:1348` defaults `internal-border-width` to 2 px on all
//! edges, `src/nsterm.m:10586-10608` (`[EmacsScroller scrollerWidth]`) &
//! `src/nsfns.m:2526-2542` size the default scroll bar from AppKit's
//! `[NSScroller scrollerWidthForControlSize:NSControlSizeRegular scrollerStyle:NSScrollerStyleLegacy]`
//! (17 px on macOS 26, 15 px on macOS 15), and `gui_figure_window_size`
//! reserves both outside the initial text grid so the first frame realizes the
//! exact same native width/height, text width/height, columns/lines, and
//! scroll-bar thickness as GNU.
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)

(run-at-time
 0.3 nil
 (lambda ()
   (condition-case err
       (with-temp-file (getenv "NEOMACS_MAC_STARTUP_RESULT")
         (insert (format "STARTUP %d %d %d %d %d %d %d %d %d %d %d %d\nMAC-STARTUP-PASS\n"
                         (frame-parameter nil 'scroll-bar-width)
                         (frame-scroll-bar-width)
                         (window-scroll-bar-width)
                         (frame-internal-border-width)
                         (frame-char-width)
                         (frame-char-height)
                         (frame-width)
                         (frame-height)
                         (frame-text-width)
                         (frame-text-height)
                         (frame-native-width)
                         (frame-native-height))))
     (error
      (with-temp-file (getenv "NEOMACS_MAC_STARTUP_RESULT")
        (insert (format "ERR %S\n" err)))))
   (kill-emacs 0)))
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
struct StartupSnap {
    param_sbw: i64,
    frame_sbw: i64,
    win_sbw: i64,
    ibw: i64,
    char_w: i64,
    char_h: i64,
    cols: i64,
    lines: i64,
    text_w: i64,
    text_h: i64,
    native_w: i64,
    native_h: i64,
}

fn parse(output: &str) -> StartupSnap {
    let line = output
        .lines()
        .find_map(|l| l.strip_prefix("STARTUP "))
        .unwrap_or_else(|| panic!("missing STARTUP record:\n{output}"));
    let f: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(f.len(), 12, "malformed STARTUP record: {line}");
    let n = |idx: usize| f[idx].parse::<i64>().expect("integer field");
    StartupSnap {
        param_sbw: n(0),
        frame_sbw: n(1),
        win_sbw: n(2),
        ibw: n(3),
        char_w: n(4),
        char_h: n(5),
        cols: n(6),
        lines: n(7),
        text_w: n(8),
        text_h: n(9),
        native_w: n(10),
        native_h: n(11),
    }
}

fn observe(
    root: &Path,
    dir: &neomacs_gui_tests::TestScratchDir,
    binary: &Path,
) -> (StartupSnap, String) {
    let script = dir.join("probe.el");
    let result_path = dir.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write macOS startup-geometry probe");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        dir,
        GuiScenario::new("macos-startup-geometry", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_MAC_STARTUP_RESULT",
        result_path.to_string_lossy().into_owned(),
    );
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let raw = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{raw}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(raw.contains("MAC-STARTUP-PASS"), "{context}");
    (parse(&raw), raw)
}

fn neo_binary(root: &Path) -> PathBuf {
    neomacs_test_env::neomacs_binary_path(root)
}

#[test]
fn macos_startup_frame_native_width_and_scroll_bar_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let gnu_artifacts = neomacs_gui_tests::TestScratchDir::new("macos-startup-geometry-gnu")
        .expect("create owned GNU scratch");
    let neo_artifacts = neomacs_gui_tests::TestScratchDir::new("macos-startup-geometry-neo")
        .expect("create owned Neo scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neomacs_bin = neo_binary(&root);

    let (gnu, gnu_out) = observe(&root, &gnu_artifacts, &oracle.executable_path());
    let (neo, neo_out) = observe(&root, &neo_artifacts, &neomacs_bin);
    let diag = format!("GNU:\n{gnu_out}\nNeomacs:\n{neo_out}");

    assert_eq!(
        neo.param_sbw, gnu.param_sbw,
        "scroll-bar-width param\n{diag}"
    );
    assert_eq!(
        neo.frame_sbw, gnu.frame_sbw,
        "frame-scroll-bar-width\n{diag}"
    );
    assert_eq!(neo.win_sbw, gnu.win_sbw, "window-scroll-bar-width\n{diag}");
    assert_eq!(neo.ibw, gnu.ibw, "frame-internal-border-width\n{diag}");
    assert_eq!(neo.char_w, gnu.char_w, "frame-char-width\n{diag}");
    assert_eq!(neo.char_h, gnu.char_h, "frame-char-height\n{diag}");
    assert_eq!(neo.cols, gnu.cols, "frame-width (columns)\n{diag}");
    assert_eq!(neo.lines, gnu.lines, "frame-height (lines)\n{diag}");
    assert_eq!(neo.text_w, gnu.text_w, "frame-text-width\n{diag}");
    assert_eq!(neo.text_h, gnu.text_h, "frame-text-height\n{diag}");
    assert_eq!(neo.native_w, gnu.native_w, "frame-native-width\n{diag}");
    assert_eq!(neo.native_h, gnu.native_h, "frame-native-height\n{diag}");
}

#[test]
fn macos_native_display_contract_matches_gnu_system_font_fboundp_and_resizes() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neomacs_bin = neo_binary(&root);

    // 1. Live GNU 31.1 macos-ns oracle: font-get-system-font and
    //    font-get-system-normal-font are xsettings.c (X11/Linux) / haikufont.c
    //    only and must be unbound (nil) on macOS.
    let fbound_dir = neomacs_gui_tests::TestScratchDir::new("macos-native-display-gnu-fboundp")
        .expect("create owned GNU fboundp scratch");
    let fbound_script = fbound_dir.join("fboundp.el");
    let fbound_out = fbound_dir.join("out.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(
        &fbound_script,
        r#"(run-at-time 0.2 nil (lambda ()
  (with-temp-file (getenv "NEOMACS_SYSFONT_FBOUNDP_OUT")
    (insert (format "%S %S\n" (fboundp 'font-get-system-font) (fboundp 'font-get-system-normal-font))))
  (kill-emacs 0)))"#,
    )
    .expect("write fboundp probe");
    let gnu_res = GuiTestPlan::new(
        GuiBackend::Macos,
        &root,
        &fbound_dir,
        GuiScenario::new("gnu-sysfont-fboundp", &fbound_script),
    )
    .without_paint_proof()
    .with_program(oracle.executable_path())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fbound_script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_SYSFONT_FBOUNDP_OUT",
        fbound_out.to_string_lossy().into_owned(),
    )
    .run_with(
        &mut ProcessGuiCommandRunner,
        GuiRunOptions::with_timeout(Duration::from_secs(30)),
    )
    .unwrap();
    assert!(
        !gnu_res.timed_out && gnu_res.exit_code == Some(0),
        "{gnu_res:#?}"
    );
    assert_eq!(
        fs::read_to_string(&fbound_out).unwrap().trim(),
        "nil nil",
        "GNU 31.1 macos-ns must not bind font-get-system-font / font-get-system-normal-font"
    );

    // 2. Run the native-display-contract.el fixture on Neomacs (without
    //    requiring locked-console PNG readback) to verify initial 80-col
    //    geometry, unbound system-font predicates, 91-col resize, and font
    //    height resize end to end.
    let neo_dir = neomacs_gui_tests::TestScratchDir::new("macos-native-display-neo-contract")
        .expect("create owned Neo contract scratch");
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/native-display-contract.el");
    let result = GuiTestPlan::new(
        GuiBackend::Macos,
        &root,
        &neo_dir,
        GuiScenario::new("native-display-contract", &fixture),
    )
    .without_paint_proof()
    .with_program(neomacs_bin)
    .run_with(
        &mut ProcessGuiCommandRunner,
        GuiRunOptions::with_timeout(Duration::from_secs(30)),
    )
    .unwrap();
    let stdout = fs::read_to_string(&result.artifacts.stdout).unwrap_or_default();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "native-display-contract.el failed on macOS:\n{result:#?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(&result.artifacts.gui_state).unwrap()).unwrap();
    assert_eq!(state["columns"], 91);
    assert_eq!(state["contract"], "native-display");
    let snapshot: serde_json::Value =
        serde_json::from_slice(&fs::read(&result.artifacts.frame_snapshot_json).unwrap()).unwrap();
    assert!(snapshot.is_object());
}
