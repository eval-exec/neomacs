//! macOS native title-bar geometry contract against GNU Emacs 31.1 (`macos-ns`).
//!
//! GNU Emacs `src/nsfns.m:3554-3614` (`Fns_frame_geometry` / `Fns_frame_edges`)
//! includes the native NSWindow title bar (`FRAME_NS_TITLEBAR_HEIGHT (f)`,
//! 32 px on decorated non-fullscreen frames, 0 px on undecorated/fullscreen
//! frames) in `title-bar-size`, `outer-size`, `outer-edges`, `frame-outer-height`,
//! and the top offset of `native-edges` / `inner-edges`.
//!
//! Neomacs uses an overlay title bar (`NSWindowStyleMaskFullSizeContentView`)
//! where `window.safe_area()` reports the native title-bar inset, while
//! `Frame::width`/`height` store the content rectangle below the title bar.
//! Both `frame-geometry` and `frame-edges` must include those native frame
//! insets so Lisp sees the real outer NSWindow dimensions and properly nested
//! outer / native / inner rectangles matching GNU.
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
(defvar mac-geom-log nil)

(defun mac-geom-snap (tag f)
  (let* ((g (frame-geometry f))
         (outer (frame-edges f 'outer-edges))
         (native (frame-edges f 'native-edges))
         (inner (frame-edges f 'inner-edges))
         (outer-size (cdr (assq 'outer-size g)))
         (title-size (cdr (assq 'title-bar-size g)))
         (menu-size (cdr (assq 'menu-bar-size g)))
         (tool-size (cdr (assq 'tool-bar-size g)))
         (tab-size (or (cdr (assq 'tab-bar-size g)) '(0 . 0)))
         (ibw (or (cdr (assq 'internal-border-width g)) 0)))
    (push (format "SNAP %s %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d"
                  tag
                  (nth 0 outer) (nth 1 outer) (nth 2 outer) (nth 3 outer)
                  (nth 0 native) (nth 1 native) (nth 2 native) (nth 3 native)
                  (nth 0 inner) (nth 1 inner) (nth 2 inner) (nth 3 inner)
                  (car outer-size) (cdr outer-size)
                  (frame-outer-width f) (frame-outer-height f)
                  (frame-native-width f) (frame-native-height f)
                  (frame-inner-width f) (frame-inner-height f)
                  (cdr title-size)
                  (cdr menu-size)
                  (cdr tool-size)
                  (+ (cdr tab-size) (* 2 ibw)))
          mac-geom-log)))

(defun mac-geom-run ()
  (condition-case err
      (progn
        (set-frame-position nil 180 140)
        (sit-for 0.3)
        (mac-geom-snap "default" (selected-frame))
        (tool-bar-mode -1)
        (sit-for 0.3)
        (mac-geom-snap "no-toolbar" (selected-frame))
        (tool-bar-mode 1)
        (sit-for 0.3)
        (let* ((parent (selected-frame))
               (child (make-frame `((parent-frame . ,parent)
                                    (left . 20)
                                    (top . 30)
                                    (width . 30)
                                    (height . 10)
                                    (minibuffer . nil)
                                    (menu-bar-lines . 0)
                                    (tool-bar-lines . 0)
                                    (tab-bar-lines . 0)))))
          (sit-for 0.3)
          (mac-geom-snap "parent-with-child" parent)
          (mac-geom-snap "child" child)
          (delete-frame child))
        (with-temp-file (getenv "NEOMACS_MAC_GEOM_RESULT")
          (dolist (line (nreverse mac-geom-log))
            (insert line "\n"))
          (insert "MAC-GEOM-PASS\n")))
    (error
     (with-temp-file (getenv "NEOMACS_MAC_GEOM_RESULT")
       (insert (format "ERR %S\n" err)))))
  (kill-emacs 0))

(run-at-time 0.5 nil #'mac-geom-run)
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
struct GeomSnap {
    tag: String,
    outer: [i64; 4],
    native: [i64; 4],
    inner: [i64; 4],
    outer_size: (i64, i64),
    frame_outer: (i64, i64),
    frame_native: (i64, i64),
    frame_inner: (i64, i64),
    title_h: i64,
    menu_h: i64,
    tool_h: i64,
    tab_plus_borders: i64,
}

fn parse(output: &str) -> Vec<GeomSnap> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("SNAP "))
        .map(|record| {
            let f: Vec<&str> = record.split_whitespace().collect();
            assert_eq!(f.len(), 25, "malformed SNAP record: {record}");
            let n = |idx: usize| f[idx].parse::<i64>().expect("integer field");
            GeomSnap {
                tag: f[0].to_owned(),
                outer: [n(1), n(2), n(3), n(4)],
                native: [n(5), n(6), n(7), n(8)],
                inner: [n(9), n(10), n(11), n(12)],
                outer_size: (n(13), n(14)),
                frame_outer: (n(15), n(16)),
                frame_native: (n(17), n(18)),
                frame_inner: (n(19), n(20)),
                title_h: n(21),
                menu_h: n(22),
                tool_h: n(23),
                tab_plus_borders: n(24),
            }
        })
        .collect()
}

fn observe(
    root: &Path,
    artifacts: &neomacs_gui_tests::TestScratchDir,
    binary: &Path,
) -> (Vec<GeomSnap>, String) {
    let dir = artifacts;
    let script = dir.join("probe.el");
    let result_path = dir.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write macOS frame-geometry probe");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        dir,
        GuiScenario::new("macos-frame-geometry", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_MAC_GEOM_RESULT",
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
    assert!(raw.contains("MAC-GEOM-PASS"), "{context}");
    (parse(&raw), raw)
}

fn neo_binary(root: &Path) -> PathBuf {
    neomacs_test_env::neomacs_binary_path(root)
}

#[test]
fn macos_frame_geometry_and_edges_include_native_titlebar_like_gnu() {
    let root = neomacs_infra::workspace_root();
    let gnu_artifacts = neomacs_gui_tests::TestScratchDir::new("macos-frame-geometry-gnu")
        .expect("create owned GNU scratch");
    let neo_artifacts = neomacs_gui_tests::TestScratchDir::new("macos-frame-geometry-neo")
        .expect("create owned Neo scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neomacs_bin = neo_binary(&root);

    let (gnu, gnu_out) = observe(&root, &gnu_artifacts, &oracle.executable_path());
    let (neo, neo_out) = observe(&root, &neo_artifacts, &neomacs_bin);

    assert_eq!(gnu.len(), 4, "GNU output:\n{gnu_out}");
    assert_eq!(neo.len(), 4, "Neomacs output:\n{neo_out}");

    // Decorated top-level frames (`default` and `no-toolbar`) must report the
    // exact native macOS title-bar height from GNU (32 px) and include it in
    // `outer-size`, `outer-edges`, `frame-outer-height`, and the top offset of
    // `native-edges` / `inner-edges`.
    for idx in [0, 1] {
        let g = &gnu[idx];
        let a = &neo[idx];
        assert_eq!(a.tag, g.tag);
        assert!(
            g.title_h > 0,
            "expected positive GNU macOS title-bar height at {}:\n{gnu_out}",
            g.tag
        );
        assert_eq!(
            a.title_h, g.title_h,
            "title-bar-size height diverged at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.tool_h, g.tool_h,
            "tool-bar-size height diverged at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.outer_size, a.frame_outer,
            "outer-size and frame-outer-width/height must agree at {}:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            (a.outer[2] - a.outer[0], a.outer[3] - a.outer[1]),
            a.frame_outer,
            "outer-edges span must equal frame-outer-width/height at {}:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.frame_outer.1,
            a.title_h + a.menu_h + a.tool_h + a.frame_native.1,
            "frame-outer-height must equal title + menu + tool + native at {}:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.frame_native.1,
            a.frame_inner.1 + a.tab_plus_borders,
            "frame-native-height must equal inner + tab + 2*ibw at {}:\n{neo_out}",
            a.tag
        );
        // GNU `src/nsfns.m:3568-3589`: on macOS NS, `native-edges` starts right
        // below the title bar (containing the external NSToolbar band), while
        // `inner-edges` skips the toolbar + internal border.
        for (label, s) in [("GNU", g), ("Neomacs", a)] {
            assert_eq!(
                s.native[1],
                s.outer[1] + s.title_h + s.menu_h,
                "{label} native-edges top must sit below title bar at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
                s.tag
            );
            assert_eq!(
                s.native[3] - s.native[1],
                s.frame_native.1 + s.tool_h,
                "{label} native-edges height must equal frame-native-height + tool_h at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
                s.tag
            );
            assert_eq!(
                s.inner[3] - s.inner[1],
                s.frame_inner.1,
                "{label} inner-edges height must equal frame-inner-height at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
                s.tag
            );
        }
    }

    // Child frame: no own title bar, and its display-relative outer-edges sit
    // below the parent's title bar + external toolbar at
    // `(parent_native_left + 20, parent_native_top + parent_tool_h + 30)`.
    let neo_parent = &neo[2];
    let neo_child = &neo[3];
    assert_eq!(
        neo_child.title_h, 0,
        "child frame must have 0 title-bar height:\n{neo_out}"
    );
    assert_eq!(
        (neo_child.outer[0], neo_child.outer[1]),
        (
            neo_parent.native[0] + 20,
            neo_parent.native[1] + neo_parent.tool_h + 30,
        ),
        "child frame outer-edges origin must nest below parent titlebar + toolbar:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}"
    );
}

const UNDECORATED_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(defvar mac-undec-log nil)

(defun mac-undec-snap (tag)
  (let* ((g (frame-geometry))
         (title-size (cdr (assq 'title-bar-size g)))
         (outer (frame-edges nil 'outer-edges))
         (native (frame-edges nil 'native-edges))
         (workarea (frame-monitor-workarea)))
    (push (format "USNAP %s %s %s %d %d %d %d %d %d %d %d %d %d %d %d"
                  tag
                  (if (frame-parameter nil 'undecorated) "t" "nil")
                  (or (frame-parameter nil 'fullscreen) "nil")
                  (cdr title-size)
                  (nth 0 outer) (nth 1 outer) (nth 2 outer) (nth 3 outer)
                  (nth 0 native) (nth 1 native) (nth 2 native) (nth 3 native)
                  (nth 2 workarea) (nth 3 workarea)
                  (frame-outer-height))
          mac-undec-log)))

(defun mac-undec-run ()
  (condition-case err
      (progn
        (set-frame-position nil 180 140)
        (sit-for 0.3)
        (mac-undec-snap "decorated")
        (set-frame-parameter nil 'undecorated t)
        (sit-for 0.3)
        (mac-undec-snap "undecorated")
        (set-frame-parameter nil 'fullscreen 'maximized)
        (sit-for 0.3)
        (mac-undec-snap "undec-maximized")
        (set-frame-parameter nil 'fullscreen nil)
        (sit-for 0.3)
        (mac-undec-snap "undec-restored")
        (set-frame-parameter nil 'undecorated nil)
        (sit-for 0.3)
        (mac-undec-snap "redecorated")
        (with-temp-file (getenv "NEOMACS_MAC_GEOM_RESULT")
          (dolist (line (nreverse mac-undec-log))
            (insert line "\n"))
          (insert "MAC-UNDEC-PASS\n")))
    (error
     (with-temp-file (getenv "NEOMACS_MAC_GEOM_RESULT")
       (insert (format "ERR %S\n" err)))))
  (kill-emacs 0))

(run-at-time 0.5 nil #'mac-undec-run)
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
struct UndecSnap {
    tag: String,
    undecorated: bool,
    fullscreen: String,
    title_h: i64,
    outer: [i64; 4],
    native: [i64; 4],
    workarea_wh: (i64, i64),
    outer_h: i64,
}

fn parse_undec(output: &str) -> Vec<UndecSnap> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("USNAP "))
        .map(|record| {
            let f: Vec<&str> = record.split_whitespace().collect();
            assert_eq!(f.len(), 15, "malformed USNAP record: {record}");
            let n = |idx: usize| f[idx].parse::<i64>().expect("integer field");
            UndecSnap {
                tag: f[0].to_owned(),
                undecorated: f[1] == "t",
                fullscreen: f[2].to_owned(),
                title_h: n(3),
                outer: [n(4), n(5), n(6), n(7)],
                native: [n(8), n(9), n(10), n(11)],
                workarea_wh: (n(12), n(13)),
                outer_h: n(14),
            }
        })
        .collect()
}

fn observe_undec(
    root: &Path,
    artifacts: &neomacs_gui_tests::TestScratchDir,
    binary: &Path,
    run_results: &mut Vec<neomacs_gui_tests::GuiRunResult>,
) -> (Vec<UndecSnap>, String) {
    let dir = artifacts;
    let script = dir.join("undec-probe.el");
    let result_path = dir.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, UNDECORATED_PROBE_EL).expect("write macOS undecorated probe");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        dir,
        GuiScenario::new("macos-undecorated-geometry", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_MAC_GEOM_RESULT",
        result_path.to_string_lossy().into_owned(),
    );
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(15)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let raw = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{raw}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(raw.contains("MAC-UNDEC-PASS"), "{context}");
    let observed = (parse_undec(&raw), raw);
    run_results.push(result);
    observed
}

#[test]
fn macos_undecorated_toggle_and_maximize_match_gnu_without_resize_storm() {
    let root = neomacs_infra::workspace_root();
    let mut run_results = Vec::new();
    let gnu_artifacts = neomacs_gui_tests::TestScratchDir::new("macos-undecorated-gnu")
        .expect("create owned GNU scratch");
    let neo_artifacts = neomacs_gui_tests::TestScratchDir::new("macos-undecorated-neo")
        .expect("create owned Neo scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neomacs_bin = neo_binary(&root);

    let (gnu, gnu_out) = observe_undec(
        &root,
        &gnu_artifacts,
        &oracle.executable_path(),
        &mut run_results,
    );
    let (neo, neo_out) = observe_undec(&root, &neo_artifacts, &neomacs_bin, &mut run_results);

    assert_eq!(gnu.len(), 5, "GNU output:\n{gnu_out}");
    assert_eq!(neo.len(), 5, "Neomacs output:\n{neo_out}");

    for (g, a) in gnu.iter().zip(neo.iter()) {
        assert_eq!(a.tag, g.tag);
        assert_eq!(
            a.undecorated, g.undecorated,
            "undecorated mismatch at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.fullscreen, g.fullscreen,
            "fullscreen mismatch at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.title_h, g.title_h,
            "title-bar-size height mismatch at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
    }

    // Undecorated maximized frame must span the display workarea like GNU.
    let g_max = &gnu[2];
    let a_max = &neo[2];
    assert_eq!(a_max.tag, "undec-maximized");
    assert_eq!(
        (
            a_max.outer[2] - a_max.outer[0],
            a_max.outer[3] - a_max.outer[1]
        ),
        a_max.workarea_wh,
        "undecorated maximized outer span must fill workarea:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}"
    );
    assert_eq!(
        a_max.outer_h, g_max.outer_h,
        "undecorated maximized outer height must match GNU:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}"
    );
}
