//! macOS native per-window external `NSToolbar` contract against GNU Emacs 31.1 (`macos-ns`).
//!
//! GNU Emacs 31.1 `src/nsmenu.m:1095-1411`, `src/nsfns.m:723-779, 1451, 3554-3614`,
//! `src/nsterm.m:9220-9256, 9838-9870`, `src/nsterm.h:1062-1078`,
//! `src/keyboard.c:7241-7249, 7495-7500, 9935-9978`, `lisp/term/ns-win.el:188, 201, 612-620`:
//! 1. Top-level decorated macOS GUI frames attach a per-window native `NSToolbar`
//!    (`20 px` external toolbar chrome, `32 px` title bar) across `default`,
//!    `tb-off`/`tb-on`, `undec-t`/`undec-nil`, `maximized`, `fullboth`,
//!    `child` (`tool-bar-lines 0`), and `child-tb1` (`tool-bar-lines 1`).
//! 2. Setting `tool-bar-position` to anything other than `top` signals
//!    `(error "Tool bar position must be ‘top’")` respecting `text-quoting-style`,
//!    leaving `tool-bar-position` and frame geometry unchanged.
//! 3. Live `NSToolbarItem` semantics (in-process AppKit driver): `:enable nil`
//!    (greyed + unclickable even after `validate`), in-place `:enable` updates
//!    preserving stable item identifiers and generation, `:visible nil` (absent),
//!    `:button (:toggle/:radio . SEL)`, separators (skipped), GNU `:label` /
//!    caption / `:help` derivation, XPM/PNG/SVG image decoding, broken image
//!    skipping without crashing, live click dispatch producing GNU's
//!    `[tool-bar (KEY (FRAME tool-bar))]`, and shift-click modifier dispatch
//!    producing `[tool-bar (S-KEY (FRAME tool-bar))]`.
//! 4. AppKit `toggleToolbar:` emits `[ns-toggle-toolbar]`, invoking
//!    `ns-toggle-toolbar` to flip `tool-bar-lines` and frame geometry matching GNU.
//! 5. Two-frame isolation: separate `NSToolbar` per `NSWindow`, and stale
//!    generation clicks on an unselected frame are rejected without raising
//!    `switch-frame`.
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn neo_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

fn run_emacs_probe(
    root: &Path,
    artifacts: &Path,
    name: &str,
    binary: &Path,
    script_body: &str,
    extra_env: &[(&str, String)],
) -> String {
    let dir = neomacs_test_env::TestScratchDir::new(&scratch_label(artifacts))
        .expect("create owned GUI scratch");
    let script = dir.join("probe.el");
    let result_path = dir.join("result.txt");
    fs::write(&script, script_body).expect("write macOS toolbar probe script");
    let mut plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        &dir,
        GuiScenario::new(name, &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_MAC_TB_RESULT",
        result_path.to_string_lossy().into_owned(),
    );
    for (k, v) in extra_env {
        plan = plan.with_env(*k, v.clone());
    }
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
    assert!(raw.contains("MAC-TB-PASS"), "{context}");
    raw
}

// ============================================================================
// 1. Geometry & edges parity across default / off / on / undec / maximized /
//    fullboth / child (tb=0) / child-tb1 (tb=1)
// ============================================================================

const GEOM_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(run-at-time 25 nil (lambda () (kill-emacs 1)))
(defvar mac-tb-log nil)

(defun mac-tb-wait-until (pred &optional timeout)
  (let ((deadline (+ (float-time) (or timeout 5.0))))
    (while (and (not (funcall pred)) (< (float-time) deadline))
      (redisplay)
      (accept-process-output nil 0.02))
    (funcall pred)))

(defun mac-tb-heights (&optional f)
  (let* ((g (frame-geometry (or f (selected-frame))))
         (tb (cdr (assq 'tool-bar-size g)))
         (title (cdr (assq 'title-bar-size g))))
    (cons (cdr title) (cdr tb))))

(defun mac-tb-snap (tag &optional f)
  (let* ((f (or f (selected-frame)))
         (g (frame-geometry f))
         (tb-size (cdr (assq 'tool-bar-size g)))
         (title-size (cdr (assq 'title-bar-size g)))
         (outer (frame-edges f 'outer-edges))
         (native (frame-edges f 'native-edges))
         (inner (frame-edges f 'inner-edges)))
    (push (format "TBSNAP %s %d %s %s %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d"
                  tag
                  (or (frame-parameter f 'tool-bar-lines) 0)
                  (if (cdr (assq 'tool-bar-external g)) "t" "nil")
                  (or (cdr (assq 'tool-bar-position g)) "nil")
                  (car tb-size) (cdr tb-size)
                  (car title-size) (cdr title-size)
                  (frame-height f)
                  (frame-pixel-height f)
                  (frame-native-height f)
                  (frame-outer-height f)
                  (nth 0 outer) (nth 1 outer) (nth 2 outer) (nth 3 outer)
                  (nth 0 native) (nth 1 native) (nth 2 native) (nth 3 native)
                  (nth 1 inner) (nth 3 inner)
                  (or (cdr (assq 'internal-border-width g)) 0))
          mac-tb-log)))

(defun mac-tb-run ()
  (condition-case err
      (progn
        (set-frame-position nil 180 140)
        (mac-tb-wait-until (lambda ()
                             (let ((h (mac-tb-heights)))
                               (and (> (car h) 0) (> (cdr h) 0)))))
        (mac-tb-snap "default")

        (set-frame-parameter nil 'tool-bar-lines 0)
        (mac-tb-wait-until (lambda ()
                             (let ((h (mac-tb-heights)))
                               (and (> (car h) 0) (= (cdr h) 0)))))
        (mac-tb-snap "tb-off")

        (set-frame-parameter nil 'tool-bar-lines 1)
        (mac-tb-wait-until (lambda ()
                             (let ((h (mac-tb-heights)))
                               (and (> (car h) 0) (> (cdr h) 0)))))
        (mac-tb-snap "tb-on")

        (set-frame-parameter nil 'undecorated t)
        (mac-tb-wait-until (lambda ()
                             (equal (mac-tb-heights) '(0 . 0))))
        (mac-tb-snap "undec-t")

        (set-frame-parameter nil 'undecorated nil)
        (mac-tb-wait-until (lambda ()
                             (let ((h (mac-tb-heights)))
                               (and (> (car h) 0) (> (cdr h) 0)))))
        (mac-tb-snap "undec-nil")

        (let ((base-outer-h (frame-outer-height)))
          (set-frame-parameter nil 'fullscreen 'maximized)
          (mac-tb-wait-until (lambda ()
                               (and (eq (frame-parameter nil 'fullscreen) 'maximized)
                                    (> (frame-outer-height) base-outer-h)
                                    (> (car (mac-tb-heights)) 0)
                                    (> (cdr (mac-tb-heights)) 0)))))
        (mac-tb-snap "maximized")

        (set-frame-parameter nil 'fullscreen nil)
        (mac-tb-wait-until (lambda ()
                             (and (null (frame-parameter nil 'fullscreen))
                                  (> (car (mac-tb-heights)) 0)
                                  (> (cdr (mac-tb-heights)) 0))))

        (set-frame-parameter nil 'fullscreen 'fullboth)
        (mac-tb-wait-until (lambda ()
                             (and (eq (frame-parameter nil 'fullscreen) 'fullboth)
                                  (equal (mac-tb-heights) '(0 . 0)))))
        (mac-tb-snap "fullboth")

        (set-frame-parameter nil 'fullscreen nil)
        (mac-tb-wait-until (lambda ()
                             (and (null (frame-parameter nil 'fullscreen))
                                  (> (car (mac-tb-heights)) 0)
                                  (> (cdr (mac-tb-heights)) 0))))

        ;; GNU `ns_set_tool_bar_lines` (`src/nsfns.m:734`) returns early on
        ;; minibuffer-only frames: `tool-bar-external` is nil and no NSToolbar
        ;; is attached even when `(tool-bar-lines . 1)` is requested.
        (let ((mf (make-frame '((minibuffer . only)
                                (width . 40)
                                (height . 1)
                                (tool-bar-lines . 1)))))
          (mac-tb-wait-until (lambda () (frame-live-p mf)))
          (redisplay t)
          (mac-tb-snap "minibuf-only" mf)
          (delete-frame mf))

        (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
          (dolist (line (nreverse mac-tb-log))
            (insert line "\n"))
          (insert "MAC-TB-PASS\n")))
    (error
     (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
       (insert (format "ERR %S\n" err)))))
  (kill-emacs 0))

(run-at-time 0 nil #'mac-tb-run)
"#;

const CHILD_OVERLAY_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(run-at-time 22 nil (lambda () (kill-emacs 1)))

(defvar mac-tb-log nil)

(defun mac-tb-wait-until (pred &optional timeout)
  (let ((deadline (+ (float-time) (or timeout 5.0))))
    (while (and (not (funcall pred)) (< (float-time) deadline))
      (redisplay)
      (accept-process-output nil 0.02))
    (funcall pred)))

(defun mac-tb-snap (tag &optional frame)
  (let* ((f (or frame (selected-frame)))
         (g (frame-geometry f))
         (tb (cdr (assq 'tool-bar-size g)))
         (title (cdr (assq 'title-bar-size g)))
         (ext (cdr (assq 'tool-bar-external g)))
         (pos (or (cdr (assq 'tool-bar-position g))
                  (frame-parameter f 'tool-bar-position)))
         (outer (frame-edges f 'outer-edges))
         (native (frame-edges f 'native-edges))
         (inner (frame-edges f 'inner-edges))
         (ibw (or (frame-parameter f 'internal-border-width) 0)))
    (push
     (format
      "TBSNAP %s %d %s %s %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d %d"
      tag
      (or (frame-parameter f 'tool-bar-lines) 0)
      (if ext "t" "nil")
      (if pos (symbol-name pos) "nil")
      (car tb) (cdr tb)
      (car title) (cdr title)
      (frame-height f) (frame-pixel-height f)
      (frame-native-height f) (frame-outer-height f)
      (nth 0 outer) (nth 1 outer) (nth 2 outer) (nth 3 outer)
      (nth 0 native) (nth 1 native) (nth 2 native) (nth 3 native)
      (nth 1 inner) (nth 3 inner) ibw)
     mac-tb-log)))

(defun mac-tb-child-run ()
  (condition-case err
      (progn
        (mac-tb-wait-until
         (lambda ()
           (let ((g (frame-geometry)))
             (and (> (cdr (cdr (assq 'tool-bar-size g))) 0)
                  (> (cdr (cdr (assq 'title-bar-size g))) 0)))))
        (let ((cf (make-frame (list (cons 'parent-frame (selected-frame))
                                    '(left . 20) '(top . 30)
                                    '(width . 30) '(height . 10)
                                    '(minibuffer . nil)
                                    '(menu-bar-lines . 0)
                                    '(tool-bar-lines . 0)
                                    '(tab-bar-lines . 0)))))
          (mac-tb-wait-until (lambda () (frame-live-p cf)))
          (redisplay t)
          (mac-tb-snap "child" cf)
          (delete-frame cf))

        (let ((cf1 (make-frame (list (cons 'parent-frame (selected-frame))
                                     '(left . 20) '(top . 30)
                                     '(width . 30) '(height . 10)
                                     '(minibuffer . nil)
                                     '(menu-bar-lines . 0)
                                     '(tool-bar-lines . 1)
                                     '(tab-bar-lines . 0)))))
          (mac-tb-wait-until (lambda () (frame-live-p cf1)))
          (redisplay t)
          (mac-tb-snap "child-tb1" cf1)
          (delete-frame cf1))

        (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
          (dolist (line (nreverse mac-tb-log))
            (insert line "\n"))
          (insert "MAC-TB-PASS\n")))
    (error
     (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
       (insert (format "ERR %S\n" err)))))
  (kill-emacs 0))

(run-at-time 0 nil #'mac-tb-child-run)
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
struct TbSnap {
    tag: String,
    lines: i64,
    ext: bool,
    pos: String,
    tb_w: i64,
    tb_h: i64,
    title_w: i64,
    title_h: i64,
    fh: i64,
    fph: i64,
    fnh: i64,
    foh: i64,
    outer: [i64; 4],
    native: [i64; 4],
    inner_top: i64,
    inner_bottom: i64,
    ibw: i64,
}

fn parse_tb_snaps(raw: &str) -> Vec<TbSnap> {
    raw.lines()
        .filter_map(|line| line.strip_prefix("TBSNAP "))
        .map(|rec| {
            let f: Vec<&str> = rec.split_whitespace().collect();
            assert_eq!(f.len(), 23, "malformed TBSNAP: {rec}");
            let n = |idx: usize| f[idx].parse::<i64>().expect("int");
            TbSnap {
                tag: f[0].to_string(),
                lines: n(1),
                ext: f[2] == "t",
                pos: f[3].to_string(),
                tb_w: n(4),
                tb_h: n(5),
                title_w: n(6),
                title_h: n(7),
                fh: n(8),
                fph: n(9),
                fnh: n(10),
                foh: n(11),
                outer: [n(12), n(13), n(14), n(15)],
                native: [n(16), n(17), n(18), n(19)],
                inner_top: n(20),
                inner_bottom: n(21),
                ibw: n(22),
            }
        })
        .collect()
}

#[test]
fn macos_tool_bar_geometry_and_edges_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let base = root.join(format!(
        "target/neomacs-gui-tests/macos-tool-bar-geom-{}",
        std::process::id()
    ));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neomacs_bin = neo_binary(&root);

    let gnu_raw = run_emacs_probe(
        &root,
        &base.join("gnu"),
        "macos-tb-geom-gnu",
        &oracle.executable_path(),
        GEOM_PROBE_EL,
        &[],
    );
    let neo_raw = run_emacs_probe(
        &root,
        &base.join("neo"),
        "macos-tb-geom-neo",
        &neomacs_bin,
        GEOM_PROBE_EL,
        &[],
    );

    let gnu = parse_tb_snaps(&gnu_raw);
    let neo = parse_tb_snaps(&neo_raw);
    assert_eq!(gnu.len(), 8, "GNU:\n{gnu_raw}");
    assert_eq!(neo.len(), 8, "Neo:\n{neo_raw}");

    for (g, a) in gnu.iter().zip(neo.iter()) {
        assert_eq!(a.tag, g.tag);
        assert_eq!(
            (a.lines, a.ext, a.pos.as_str(), a.tb_h, a.title_w, a.title_h),
            (g.lines, g.ext, g.pos.as_str(), g.tb_h, g.title_w, g.title_h),
            "toolbar/titlebar chrome diverged at {}:\nGNU:\n{gnu_raw}\nNeo:\n{neo_raw}",
            a.tag
        );
        // Tool-bar width matches GNU's `outer_width - 2*ibw` whenever `tb_h > 0`, else 0.
        let expected_tb_w = if a.tb_h > 0 {
            (a.outer[2] - a.outer[0]) - 2 * a.ibw
        } else {
            0
        };
        assert_eq!(
            a.tb_w, expected_tb_w,
            "tool-bar width mismatch at {}:\nGNU:\n{gnu_raw}\nNeo:\n{neo_raw}",
            a.tag
        );
        // Exact GNU `nsfns.m:3566-3589` edge nesting equations.
        assert_eq!(
            a.foh,
            a.fnh + a.title_h + a.tb_h,
            "outer height mismatch at {}:\nNeo:\n{neo_raw}",
            a.tag
        );
        assert_eq!(
            a.native[1],
            a.outer[1] + a.title_h,
            "native top mismatch at {}:\nGNU:\n{gnu_raw}\nNeo:\n{neo_raw}",
            a.tag
        );
        assert_eq!(
            a.inner_top,
            a.native[1] + a.tb_h + a.ibw,
            "inner top mismatch at {}:\nGNU:\n{gnu_raw}\nNeo:\n{neo_raw}",
            a.tag
        );
        assert_eq!(
            a.inner_bottom,
            a.native[3] - a.ibw,
            "inner bottom mismatch at {}:\nNeo:\n{neo_raw}",
            a.tag
        );
    }

    // Confirm positive native external toolbar chrome on default/tb-on/undec-nil/maximized
    // and zero on tb-off/undec-t/fullboth/minibuf-only.
    assert!(
        neo[0].tb_h > 0 && neo[0].ext,
        "default must show NSToolbar:\n{neo_raw}"
    );
    assert_eq!((neo[1].tb_h, neo[1].ext), (0, false), "tb-off:\n{neo_raw}");
    assert_eq!(neo[2].tb_h, gnu[2].tb_h, "tb-on:\n{neo_raw}");
    assert_eq!(
        (neo[3].tb_h, neo[3].ext, neo[3].title_h),
        (0, true, 0),
        "undec-t:\n{neo_raw}"
    );
    assert_eq!(
        (neo[4].tb_h, neo[4].title_h),
        (gnu[4].tb_h, gnu[4].title_h),
        "undec-nil:\n{neo_raw}"
    );
    assert_eq!(neo[5].tb_h, gnu[5].tb_h, "maximized tb_h:\n{neo_raw}");
    assert_eq!(
        (neo[6].tb_h, neo[6].ext, neo[6].title_h),
        (0, true, 0),
        "fullboth must report (0, 0) chrome with tool-bar-external t:\n{neo_raw}"
    );
    assert_eq!(
        (neo[7].ext, neo[7].tb_h),
        (false, 0),
        "minibuf-only must never enable tool-bar-external or attach NSToolbar:\n{neo_raw}"
    );
}

/// Neomacs-specific child-frame GPU-overlay toolbar invariants.
///
/// Intentional divergence from GNU `macos-ns` (tracked in
/// `tmp/v10x/LOCAL-ISSUES.md`): GNU creates child frames as separate titled
/// `NSWindow`s, whereas Neomacs renders child frames as GPU overlays without a
/// separate `NSWindow`. Accordingly, `tool-bar-lines`, `tool-bar-external`, and
/// `tool-bar-position` match GNU (`nsfns.m:743-745, 1451, 3606-3607`), while
/// both `title-bar-size` and `tool-bar-size` remain `(0 . 0)` with zero
/// in-window GPU tool-bar pixels.
#[test]
fn macos_tool_bar_child_frame_overlay_invariants() {
    let root = neomacs_infra::workspace_root();
    let base = root.join(format!(
        "target/neomacs-gui-tests/macos-tool-bar-child-{}",
        std::process::id()
    ));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neomacs_bin = neo_binary(&root);

    let gnu_raw = run_emacs_probe(
        &root,
        &base.join("gnu"),
        "macos-tb-child-gnu",
        &oracle.executable_path(),
        CHILD_OVERLAY_PROBE_EL,
        &[],
    );
    let neo_raw = run_emacs_probe(
        &root,
        &base.join("neo"),
        "macos-tb-child-neo",
        &neomacs_bin,
        CHILD_OVERLAY_PROBE_EL,
        &[],
    );

    let gnu = parse_tb_snaps(&gnu_raw);
    let neo = parse_tb_snaps(&neo_raw);
    assert_eq!(gnu.len(), 2, "GNU:\n{gnu_raw}");
    assert_eq!(neo.len(), 2, "Neo:\n{neo_raw}");

    for (g, a) in gnu.iter().zip(neo.iter()) {
        assert_eq!(a.tag, g.tag);
        // Logical toolbar parameters match GNU; overlay chrome stays (0 . 0).
        assert_eq!(
            (a.lines, a.ext, a.pos.as_str(), a.tb_h, a.title_w, a.title_h),
            (g.lines, g.ext, g.pos.as_str(), 0, 0, 0),
            "child overlay toolbar/titlebar invariants diverged at {}:\nGNU:\n{gnu_raw}\nNeo:\n{neo_raw}",
            a.tag,
        );
        assert_eq!(a.tb_w, 0);
        assert_eq!(a.foh, a.fnh);
        assert_eq!(a.native[1], a.outer[1]);
        assert_eq!(a.inner_top, a.native[1] + a.ibw);
        assert_eq!(a.inner_bottom, a.native[3] - a.ibw);
    }
    assert_eq!(
        (neo[0].lines, neo[0].ext, neo[0].tb_h, neo[0].title_h),
        (0, false, 0, 0),
        "child:\n{neo_raw}"
    );
    assert_eq!(
        (neo[1].lines, neo[1].ext, neo[1].tb_h, neo[1].title_h),
        (1, true, 0, 0),
        "child-tb1 must report tool-bar-external t matching GNU and zero GPU toolbar:\n{neo_raw}"
    );
}

// ============================================================================
// 2. `tool-bar-position` parity (`bottom`/`left`/`right` error + unchanged frame)
// ============================================================================

const POS_PROBE_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(run-at-time 22 nil (lambda () (kill-emacs 1)))

(defun mac-tb-wait-until (pred &optional timeout)
  (let ((deadline (+ (float-time) (or timeout 5.0))))
    (while (and (not (funcall pred)) (< (float-time) deadline))
      (redisplay)
      (accept-process-output nil 0.02))
    (funcall pred)))

(defun mac-tb-pos-run ()
  (let ((rows nil))
    (mac-tb-wait-until (lambda ()
                         (> (cdr (cdr (assq 'tool-bar-size (frame-geometry)))) 0)))
    (let ((geom-before (frame-geometry)))
      (dolist (style '(curve grave straight))
        (dolist (pos '(bottom left right))
          (let* ((text-quoting-style style)
                 (res (condition-case err
                          (progn
                            (modify-frame-parameters nil (list (cons 'tool-bar-position pos)))
                            'ok)
                        (error err)))
                 (pos-after (frame-parameter nil 'tool-bar-position)))
            (push (format "POS %s %s %S %s" style pos res pos-after) rows))))
      (let* ((text-quoting-style 'curve)
             (mk-res (condition-case err
                         (let ((f (make-frame '((tool-bar-position . bottom)))))
                           (delete-frame f)
                           'ok)
                       (error err))))
        (push (format "MAKE %S" mk-res) rows))
      (push (format "UNCHANGED %s" (if (equal geom-before (frame-geometry)) "t" "nil")) rows)
      ;; Setting `top` must succeed.
      (modify-frame-parameters nil '((tool-bar-position . top)))
      (push (format "TOP %s" (frame-parameter nil 'tool-bar-position)) rows))
    (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
      (dolist (line (nreverse rows))
        (insert line "\n"))
      (insert "MAC-TB-PASS\n")))
  (kill-emacs 0))

(run-at-time 0 nil #'mac-tb-pos-run)
"#;

#[test]
fn macos_tool_bar_position_error_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let base = root.join(format!(
        "target/neomacs-gui-tests/macos-tool-bar-pos-{}",
        std::process::id()
    ));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neomacs_bin = neo_binary(&root);

    let gnu_raw = run_emacs_probe(
        &root,
        &base.join("gnu"),
        "macos-tb-pos-gnu",
        &oracle.executable_path(),
        POS_PROBE_EL,
        &[],
    );
    let neo_raw = run_emacs_probe(
        &root,
        &base.join("neo"),
        "macos-tb-pos-neo",
        &neomacs_bin,
        POS_PROBE_EL,
        &[],
    );

    assert_eq!(
        neo_raw, gnu_raw,
        "tool-bar-position error contract diverged:\nGNU:\n{gnu_raw}\nNeo:\n{neo_raw}"
    );
    assert!(neo_raw.contains("UNCHANGED t"), "{neo_raw}");
    assert!(neo_raw.contains("TOP top"), "{neo_raw}");
}

// ============================================================================
// 3. Live NSToolbar items, images (XPM/PNG/SVG/broken), label/caption/help,
//    enable/visible/toggle, in-place reuse, click + shift-click dispatch
//    (`gui-test-control` AppKit driver — Neomacs-only in-process check)
// ============================================================================

/// Minimal valid 16x16 RGBA PNG bytes (generated offline, zero external deps).
#[cfg(feature = "gui-test-control")]
fn write_test_png(path: &Path) {
    let mut img = image::RgbaImage::new(16, 16);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = if (x + y) % 2 == 0 {
            image::Rgba([0x22, 0x88, 0xee, 0xff])
        } else {
            image::Rgba([0xee, 0x55, 0x22, 0xff])
        };
    }
    img.save(path).expect("write test png");
}

#[cfg(feature = "gui-test-control")]
fn write_test_svg(path: &Path) {
    fs::write(
        path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" rx="2" fill="#2a9d8f"/></svg>"##,
    )
    .expect("write test svg");
}

#[cfg(feature = "gui-test-control")]
const ITEMS_CTL_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(run-at-time 22 nil (lambda () (kill-emacs 1)))

(defvar mac-tb-ctl-dir (getenv "NEOMACS_MACOS_TOOLBAR_TEST_CONTROL"))
(defvar mac-tb-clicked nil)
(defvar mac-tb-shift-clicked nil)
(defvar mac-tb-rcmd-clicked nil)
(defvar mac-tb-lcmd-clicked nil)
(defvar mac-tb-fn-clicked nil)
(defvar mac-tb-disabled-hits 0)
(defvar mac-tb-enable-flag nil)
(defvar mac-tb-log nil)

(defun mac-tb-ctl-rpc (cmd)
  (let ((cmd-file (expand-file-name "cmd" mac-tb-ctl-dir))
        (resp-file (expand-file-name "resp" mac-tb-ctl-dir))
        (deadline (+ (float-time) 5.0))
        (reply nil))
    (when (file-exists-p resp-file) (delete-file resp-file))
    (with-temp-file cmd-file (insert cmd "\n"))
    (while (and (not reply) (< (float-time) deadline))
      (accept-process-output nil 0.02)
      (when (file-exists-p resp-file)
        (setq reply (with-temp-buffer
                      (insert-file-contents resp-file)
                      (buffer-string)))
        (delete-file resp-file)))
    (or reply "ERR timeout")))

(defun mac-tb-wait-until (pred &optional timeout)
  (let ((deadline (+ (float-time) (or timeout 5.0))))
    (while (and (not (funcall pred)) (< (float-time) deadline))
      (redisplay)
      (accept-process-output nil 0.02))
    (funcall pred)))

(defun mac-tb-parse-gen (insp)
  (when (string-match "FRAME id=[0-9]+ attached=[a-z]+ visible=[a-z]+ gen=\\([0-9]+\\)" insp)
    (match-string 1 insp)))

(defun mac-tb-cmd-xpm ()
  (interactive)
  (let* ((vec (this-command-keys-vector))
         (ev (and (>= (length vec) 2) (aref vec 1))))
    (setq mac-tb-clicked
          (list 'xpm
                (length vec)
                (aref vec 0)
                (and (consp ev) (car ev))
                (and (consp ev) (consp (cadr ev)) (cadr (cadr ev)))))))

(defun mac-tb-cmd-shift-xpm ()
  (interactive)
  (let* ((vec (this-command-keys-vector))
         (ev (and (>= (length vec) 2) (aref vec 1))))
    (setq mac-tb-shift-clicked
          (list 'shift-xpm
                (length vec)
                (aref vec 0)
                (and (consp ev) (car ev))
                (and (consp ev) (consp (cadr ev)) (cadr (cadr ev)))))))

(defun mac-tb-cmd-meta-xpm ()
  (interactive)
  (let* ((vec (this-command-keys-vector))
         (ev (and (>= (length vec) 2) (aref vec 1))))
    (setq mac-tb-rcmd-clicked
          (list 'rcmd-xpm
                (length vec)
                (aref vec 0)
                (and (consp ev) (car ev))
                (and (consp ev) (consp (cadr ev)) (cadr (cadr ev)))))))

(defun mac-tb-cmd-super-xpm ()
  (interactive)
  (let* ((vec (this-command-keys-vector))
         (ev (and (>= (length vec) 2) (aref vec 1))))
    (setq mac-tb-lcmd-clicked
          (list 'lcmd-xpm
                (length vec)
                (aref vec 0)
                (and (consp ev) (car ev))
                (and (consp ev) (consp (cadr ev)) (cadr (cadr ev)))))))

(defun mac-tb-cmd-hyper-xpm ()
  (interactive)
  (let* ((vec (this-command-keys-vector))
         (ev (and (>= (length vec) 2) (aref vec 1))))
    (setq mac-tb-fn-clicked
          (list 'fn-xpm
                (length vec)
                (aref vec 0)
                (and (consp ev) (car ev))
                (and (consp ev) (consp (cadr ev)) (cadr (cadr ev)))))))

(defun mac-tb-cmd-disabled ()
  (interactive)
  (setq mac-tb-disabled-hits (1+ mac-tb-disabled-hits)))

(defun mac-tb-items-finish ()
  (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
    (dolist (line (nreverse mac-tb-log))
      (insert line "\n"))
    (insert (format "CLICKED=%S\n" mac-tb-clicked))
    (insert (format "SHIFT-CLICKED=%S\n" mac-tb-shift-clicked))
    (insert (format "RCMD-CLICKED=%S\n" mac-tb-rcmd-clicked))
    (insert (format "LCMD-CLICKED=%S\n" mac-tb-lcmd-clicked))
    (insert (format "FN-CLICKED=%S\n" mac-tb-fn-clicked))
    (insert (format "DISABLED-HITS=%d\n" mac-tb-disabled-hits))
    (insert "MAC-TB-PASS\n"))
  (kill-emacs 0))

(defun mac-tb-items-step6 ()
  (if (or mac-tb-fn-clicked (> (float-time) mac-tb-step-deadline))
      (mac-tb-items-finish)
    (run-at-time 0.02 nil #'mac-tb-items-step6)))

(defun mac-tb-items-step5 ()
  (if (or mac-tb-lcmd-clicked (> (float-time) mac-tb-step-deadline))
      (progn
        ;; `ns-function-modifier = hyper`: fn-click gives `[tool-bar (H-tb-xpm ...)]`.
        (push (concat "FN-CLICK=" (mac-tb-ctl-rpc "click_mod 0 tb-xpm fn")) mac-tb-log)
        (setq mac-tb-step-deadline (+ (float-time) 5.0))
        (run-at-time 0.02 nil #'mac-tb-items-step6))
    (run-at-time 0.02 nil #'mac-tb-items-step5)))

(defun mac-tb-items-step4 ()
  (if (or mac-tb-rcmd-clicked (> (float-time) mac-tb-step-deadline))
      (progn
        ;; Left Command stays `super` (`s-tb-xpm`) while Right Command is `meta`.
        (push (concat "LCMD-CLICK=" (mac-tb-ctl-rpc "click_mod 0 tb-xpm lcmd")) mac-tb-log)
        (setq mac-tb-step-deadline (+ (float-time) 5.0))
        (run-at-time 0.02 nil #'mac-tb-items-step5))
    (run-at-time 0.02 nil #'mac-tb-items-step4)))

(defun mac-tb-items-step3b ()
  ;; Causal render-thread fence so `SetModifierPolicy` queued by the
  ;; `ns-*-modifier` variable watcher has been applied before clicking.
  (mac-tb-ctl-rpc "inspect 0")
  (push (concat "RCMD-CLICK=" (mac-tb-ctl-rpc "click_mod 0 tb-xpm rcmd")) mac-tb-log)
  (setq mac-tb-step-deadline (+ (float-time) 5.0))
  (run-at-time 0.02 nil #'mac-tb-items-step4))

(defun mac-tb-items-step3 ()
  (if (or mac-tb-shift-clicked (> (float-time) mac-tb-step-deadline))
      (progn
        ;; Configure `ns-right-command-modifier = meta` and `ns-function-modifier = hyper`;
        ;; the variable watcher schedules a 0s timer to push `ModifierPolicy`.
        (setq ns-right-command-modifier 'meta
              ns-function-modifier 'hyper)
        (run-at-time 0.05 nil #'mac-tb-items-step3b))
    (run-at-time 0.02 nil #'mac-tb-items-step3)))

(defvar mac-tb-step-deadline 0.0)

(defun mac-tb-items-step2 ()
  (if (or mac-tb-clicked (> (float-time) mac-tb-step-deadline))
      (progn
        ;; Trigger shift-click on tb-xpm -> `[tool-bar (S-tb-xpm (FRAME tool-bar))]`.
        (push (concat "SHIFT-CLICK=" (mac-tb-ctl-rpc "click_mod 0 tb-xpm shift")) mac-tb-log)
        (setq mac-tb-step-deadline (+ (float-time) 5.0))
        (run-at-time 0.02 nil #'mac-tb-items-step3))
    (run-at-time 0.02 nil #'mac-tb-items-step2)))

(defun mac-tb-items-run ()
  (condition-case err
      (let ((xpm-path (expand-file-name "images/new.xpm" data-directory))
            (png-path (getenv "NEOMACS_TEST_TB_PNG"))
            (svg-path (getenv "NEOMACS_TEST_TB_SVG"))
            (broken-path "/tmp/neomacs-missing-toolbar-icon-999999.xpm")
            (map (make-sparse-keymap)))
        (define-key map [tb-xpm]
          `(menu-item "XpmBtn" mac-tb-cmd-xpm
                      :image (image :type xpm :file ,xpm-path)
                      :help "XPM tooltip"))
        (define-key map [S-tb-xpm] #'mac-tb-cmd-shift-xpm)
        (define-key map [M-tb-xpm] #'mac-tb-cmd-meta-xpm)
        (define-key map [s-tb-xpm] #'mac-tb-cmd-super-xpm)
        (define-key map [H-tb-xpm] #'mac-tb-cmd-hyper-xpm)
        (define-key map [tb-empty-help]
          `(menu-item "NoLeakCaption" mac-tb-cmd-xpm
                      :image (image :type xpm :file ,xpm-path)
                      :help ""))
        (define-key map [tb-png]
          `(menu-item "PngBtn" mac-tb-cmd-xpm
                      :image (image :type png :file ,png-path)
                      :help "PNG tooltip"))
        (define-key map [tb-svg]
          `(menu-item "SvgBtn" mac-tb-cmd-xpm
                      :image (image :type svg :file ,svg-path)
                      :help "SVG tooltip"))
        (define-key map [tb-lbl]
          `(menu-item "do-foo..." mac-tb-cmd-xpm
                      :image (image :type xpm :file ,xpm-path)))
        (define-key map [tb-expl]
          `(menu-item "Long caption text" mac-tb-cmd-xpm
                      :label "Short"
                      :image (image :type xpm :file ,xpm-path)))
        (define-key map [tb-disabled]
          `(menu-item "DisBtn" mac-tb-cmd-disabled
                      :image (image :type xpm :file ,xpm-path)
                      :help "Disabled tooltip"
                      :enable mac-tb-enable-flag))
        (define-key map [tb-hidden]
          `(menu-item "HidBtn" mac-tb-cmd-disabled
                      :image (image :type xpm :file ,xpm-path)
                      :visible nil))
        (define-key map [tb-toggle]
          `(menu-item "TogBtn" mac-tb-cmd-xpm
                      :image (image :type xpm :file ,xpm-path)
                      :button (:toggle . t)))
        (define-key map [tb-radio]
          `(menu-item "RadBtn" mac-tb-cmd-xpm
                      :image (image :type xpm :file ,xpm-path)
                      :button (:radio . nil)))
        (define-key map [separator-1] '(menu-item "--"))
        (define-key map [tb-broken]
          `(menu-item "BrkBtn" mac-tb-cmd-disabled
                      :image (image :type xpm :file ,broken-path)))
        (setq-local tool-bar-map map)
        (force-mode-line-update t)
        (redisplay t)
        (let ((insp ""))
          (mac-tb-wait-until
           (lambda ()
             (setq insp (mac-tb-ctl-rpc "inspect 0"))
             (and (string-match-p "\ttb-xpm\t" insp)
                  (string-match-p "\ttb-disabled\t" insp))))
          (let* ((gen1 (mac-tb-parse-gen insp))
                 (dis-click (mac-tb-ctl-rpc "click 0 tb-disabled"))
                 (dis-raw (mac-tb-ctl-rpc "click_raw 0 tb-disabled")))
            ;; Flip `:enable` on tb-disabled in place (same key set): generation
            ;; and NSToolbarItem identifier must stay stable without rebuild.
            (setq mac-tb-enable-flag t)
            (force-mode-line-update t)
            (redisplay t)
            (let ((insp2 ""))
              (mac-tb-wait-until
               (lambda ()
                 (setq insp2 (mac-tb-ctl-rpc "inspect 0"))
                 (string-match-p "\ttb-disabled\tDisBtn\tDisabled tooltip\ttrue\t" insp2)))
              ;; Verify `frame-inhibit-implied-resize` = t keeps outer height
              ;; fixed when toggling `tool-bar-lines` (nsfns.m:770).
              (let ((foh-before (frame-outer-height))
                    (frame-inhibit-implied-resize t))
                (set-frame-parameter nil 'tool-bar-lines 0)
                (mac-tb-wait-until
                 (lambda () (= (cdr (cdr (assq 'tool-bar-size (frame-geometry)))) 0)))
                (push (format "INHIBIT-T-OUTER-EQ=%s"
                              (if (= (frame-outer-height) foh-before) "t" "nil"))
                      mac-tb-log)
                (set-frame-parameter nil 'tool-bar-lines 1)
                (mac-tb-wait-until
                 (lambda () (> (cdr (cdr (assq 'tool-bar-size (frame-geometry)))) 0))))
              (let* ((gen2 (mac-tb-parse-gen insp2))
                     (ok-click (mac-tb-ctl-rpc "click 0 tb-xpm")))
                (push (concat "INSPECT-BEGIN\n" insp "INSPECT-END") mac-tb-log)
                (push (format "GEN-STABLE=%s->%s" gen1 gen2) mac-tb-log)
                (push (concat "DIS-CLICK=" dis-click) mac-tb-log)
                (push (concat "DIS-RAW=" dis-raw) mac-tb-log)
                (push (concat "OK-CLICK=" ok-click) mac-tb-log)
                (setq mac-tb-step-deadline (+ (float-time) 5.0))
                (run-at-time 0.02 nil #'mac-tb-items-step2))))))
    (error
     (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
       (insert (format "ERR %S\n" err)))
     (kill-emacs 0))))

(run-at-time 0 nil #'mac-tb-items-run)
"#;

#[cfg(feature = "gui-test-control")]
#[test]
fn macos_tool_bar_items_images_and_click_dispatch() {
    let root = neomacs_infra::workspace_root();
    let base = root.join(format!(
        "target/neomacs-gui-tests/macos-tool-bar-items-{}",
        std::process::id()
    ));
    let neomacs_bin = neo_binary(&root);
    let ctl_dir = base.join("ctl");
    fs::create_dir_all(&ctl_dir).expect("ctl dir");
    let png_path = base.join("icon.png");
    let svg_path = base.join("icon.svg");
    write_test_png(&png_path);
    write_test_svg(&svg_path);

    let raw = run_emacs_probe(
        &root,
        &base.join("neo"),
        "macos-tb-items",
        &neomacs_bin,
        ITEMS_CTL_EL,
        &[
            (
                "NEOMACS_MACOS_TOOLBAR_TEST_CONTROL",
                ctl_dir.to_string_lossy().into_owned(),
            ),
            (
                "NEOMACS_TEST_TB_PNG",
                png_path.to_string_lossy().into_owned(),
            ),
            (
                "NEOMACS_TEST_TB_SVG",
                svg_path.to_string_lossy().into_owned(),
            ),
        ],
    );

    assert!(raw.contains("attached=true visible=true"), "{raw}");
    assert!(raw.contains("tb_h=20"), "expected 20px NSToolbar:\n{raw}");
    assert!(
        raw.contains("title_h=32"),
        "expected 32px title bar:\n{raw}"
    );
    // XPM, PNG, SVG items decoded into NSImage (`has_image=true`) with tooltips.
    assert!(
        raw.contains("\ttb-xpm\tXpmBtn\tXPM tooltip\ttrue\tfalse\tfalse\ttrue\t"),
        "missing XPM item:\n{raw}"
    );
    assert!(
        raw.contains("\ttb-png\tPngBtn\tPNG tooltip\ttrue\tfalse\tfalse\ttrue\t"),
        "missing PNG item:\n{raw}"
    );
    assert!(
        raw.contains("\ttb-svg\tSvgBtn\tSVG tooltip\ttrue\tfalse\tfalse\ttrue\t"),
        "missing SVG item:\n{raw}"
    );
    // GNU `keyboard.c:9935-9978` label derivation & `nsmenu.m:1183-1185` caption tooltip fallback.
    assert!(
        raw.contains("\ttb-lbl\tDo Foo\tdo-foo...\ttrue\tfalse\tfalse\ttrue\t"),
        "expected derived label 'Do Foo' and caption tooltip 'do-foo...':\n{raw}"
    );
    assert!(
        raw.contains("\ttb-expl\tShort\tLong caption text\ttrue\tfalse\tfalse\ttrue\t"),
        "expected explicit :label 'Short' and caption tooltip 'Long caption text':\n{raw}"
    );
    // `:enable nil` stays disabled even after `validate`, and neither click nor raw click runs it.
    assert!(
        raw.contains("\ttb-disabled\tDisBtn\tDisabled tooltip\tfalse\tfalse\tfalse\ttrue\t"),
        "disabled item must be enabled=false:\n{raw}"
    );
    assert!(raw.contains("DIS-CLICK=DISABLED "), "{raw}");
    assert!(raw.contains("DISABLED-HITS=0"), "{raw}");
    // Flipping `:enable` in place preserves generation and stable item identifier.
    let gen_line = raw
        .lines()
        .find_map(|l| l.strip_prefix("GEN-STABLE="))
        .unwrap_or("");
    let (g1, g2) = gen_line.split_once("->").unwrap_or(("", "!"));
    assert!(
        !g1.is_empty() && g1 == g2,
        "in-place :enable update must keep generation stable: {gen_line}\n{raw}"
    );
    assert!(
        raw.contains("ident=neomacs-tb-tb-xpm"),
        "NSToolbarItem must keep stable per-key identifier:\n{raw}"
    );
    assert!(
        raw.contains("INHIBIT-T-OUTER-EQ=t"),
        "frame-inhibit-implied-resize=t must keep outer height fixed on tool-bar-lines toggle:\n{raw}"
    );
    // `:button (:toggle . t)` and `:button (:radio . nil)` reflect toggle & selected state.
    assert!(
        raw.contains("\ttb-toggle\tTogBtn\tTogBtn\ttrue\ttrue\ttrue\ttrue\t"),
        "toggle item must be selected=true is_toggle=true:\n{raw}"
    );
    assert!(
        raw.contains("\ttb-radio\tRadBtn\tRadBtn\ttrue\tfalse\ttrue\ttrue\t"),
        "radio item must be selected=false is_toggle=true:\n{raw}"
    );
    // `:visible nil`, separator, and broken image items are omitted cleanly.
    assert!(
        !raw.contains("\ttb-hidden\t"),
        "hidden item must be absent:\n{raw}"
    );
    assert!(
        !raw.contains("\tseparator-1\t"),
        "separator must be skipped:\n{raw}"
    );
    assert!(
        !raw.contains("\ttb-broken\t"),
        "broken image item must be skipped:\n{raw}"
    );
    // `:help ""` stays empty (must NOT fall back to caption per GNU `nsmenu.m:1184`).
    assert!(
        raw.contains("\ttb-empty-help\tNoLeakCaption\t\ttrue\tfalse\tfalse\ttrue\t"),
        "expected :help \"\" to keep empty tooltip rather than caption fallback:\n{raw}"
    );
    // Live NSToolbarItem click dispatched `[tool-bar (tb-xpm (FRAME tool-bar))]`,
    // shift-click -> `S-tb-xpm`, right-Cmd with `ns-right-command-modifier=meta` -> `M-tb-xpm`,
    // left-Cmd -> `s-tb-xpm`, and fn with `ns-function-modifier=hyper` -> `H-tb-xpm`.
    assert!(raw.contains("OK-CLICK=OK clicked "), "{raw}");
    assert!(
        raw.contains("CLICKED=(xpm 2 tool-bar tb-xpm tool-bar)"),
        "expected GNU TOOL_BAR_EVENT [tool-bar (tb-xpm (FRAME tool-bar))]:\n{raw}"
    );
    assert!(raw.contains("SHIFT-CLICK=OK clicked "), "{raw}");
    assert!(
        raw.contains("SHIFT-CLICKED=(shift-xpm 2 tool-bar S-tb-xpm tool-bar)"),
        "expected shift-click GNU TOOL_BAR_EVENT [tool-bar (S-tb-xpm (FRAME tool-bar))]:\n{raw}"
    );
    assert!(raw.contains("RCMD-CLICK=OK clicked "), "{raw}");
    assert!(
        raw.contains("RCMD-CLICKED=(rcmd-xpm 2 tool-bar M-tb-xpm tool-bar)"),
        "expected right-Cmd click with ns-right-command-modifier=meta -> M-tb-xpm:\n{raw}"
    );
    assert!(raw.contains("LCMD-CLICK=OK clicked "), "{raw}");
    assert!(
        raw.contains("LCMD-CLICKED=(lcmd-xpm 2 tool-bar s-tb-xpm tool-bar)"),
        "expected left-Cmd click -> s-tb-xpm:\n{raw}"
    );
    assert!(raw.contains("FN-CLICK=OK clicked "), "{raw}");
    assert!(
        raw.contains("FN-CLICKED=(fn-xpm 2 tool-bar H-tb-xpm tool-bar)"),
        "expected fn click with ns-function-modifier=hyper -> H-tb-xpm:\n{raw}"
    );
}

// ============================================================================
// 4. AppKit `toggleToolbar:` -> `[ns-toggle-toolbar]` -> `ns-toggle-toolbar`
// ============================================================================

#[cfg(feature = "gui-test-control")]
const TOGGLE_GNU_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(run-at-time 22 nil (lambda () (kill-emacs 1)))

(defun mac-tb-wait-until (pred &optional timeout)
  (let ((deadline (+ (float-time) (or timeout 5.0))))
    (while (and (not (funcall pred)) (< (float-time) deadline))
      (redisplay)
      (accept-process-output nil 0.02))
    (funcall pred)))

(defun mac-tb-toggle-gnu ()
  (condition-case err
      (let* ((rows nil)
             (tb-h (lambda () (cdr (cdr (assq 'tool-bar-size (frame-geometry))))))
             (snap (lambda (tag)
                     (let* ((g (frame-geometry))
                            (tb (cdr (assq 'tool-bar-size g)))
                            (title (cdr (assq 'title-bar-size g))))
                       (push (format "TOG %s lines=%d ext=%s tb=%d title=%d"
                                     tag
                                     (or (frame-parameter nil 'tool-bar-lines) 0)
                                     (if (cdr (assq 'tool-bar-external g)) "t" "nil")
                                     (cdr tb) (cdr title))
                             rows)))))
        (mac-tb-wait-until (lambda () (> (funcall tb-h) 0)))
        (funcall snap "initial")
        (push (format "BINDING=%S" (key-binding [ns-toggle-toolbar])) rows)
        (ns-toggle-toolbar)
        (mac-tb-wait-until (lambda () (= (funcall tb-h) 0)))
        (funcall snap "after-off")
        (ns-toggle-toolbar)
        (mac-tb-wait-until (lambda () (> (funcall tb-h) 0)))
        (funcall snap "after-on")
        (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
          (dolist (line (nreverse rows)) (insert line "\n"))
          (insert "MAC-TB-PASS\n")))
    (error
     (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
       (insert (format "ERR %S\n" err)))))
  (kill-emacs 0))

(run-at-time 0 nil #'mac-tb-toggle-gnu)
"#;

#[cfg(feature = "gui-test-control")]
const TOGGLE_NEO_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(run-at-time 22 nil (lambda () (kill-emacs 1)))

(defvar mac-tb-ctl-dir (getenv "NEOMACS_MACOS_TOOLBAR_TEST_CONTROL"))
(defvar mac-tb-toggle-rows nil)
(defvar mac-tb-toggle-deadline 0.0)

(defun mac-tb-ctl-rpc (cmd)
  (let ((cmd-file (expand-file-name "cmd" mac-tb-ctl-dir))
        (resp-file (expand-file-name "resp" mac-tb-ctl-dir))
        (deadline (+ (float-time) 5.0))
        (reply nil))
    (when (file-exists-p resp-file) (delete-file resp-file))
    (with-temp-file cmd-file (insert cmd "\n"))
    (while (and (not reply) (< (float-time) deadline))
      (accept-process-output nil 0.02)
      (when (file-exists-p resp-file)
        (setq reply (with-temp-buffer
                      (insert-file-contents resp-file)
                      (buffer-string)))
        (delete-file resp-file)))
    (or reply "ERR timeout")))

(defun mac-tb-wait-until (pred &optional timeout)
  (let ((deadline (+ (float-time) (or timeout 5.0))))
    (while (and (not (funcall pred)) (< (float-time) deadline))
      (redisplay)
      (accept-process-output nil 0.02))
    (funcall pred)))

(defun mac-tb-cur-h ()
  (cdr (cdr (assq 'tool-bar-size (frame-geometry)))))

(defun mac-tb-toggle-snap (tag)
  (let* ((g (frame-geometry))
         (tb (cdr (assq 'tool-bar-size g)))
         (title (cdr (assq 'title-bar-size g))))
    (push (format "TOG %s lines=%d ext=%s tb=%d title=%d"
                  tag
                  (or (frame-parameter nil 'tool-bar-lines) 0)
                  (if (cdr (assq 'tool-bar-external g)) "t" "nil")
                  (cdr tb) (cdr title))
          mac-tb-toggle-rows)))

(defun mac-tb-toggle-step1 ()
  (mac-tb-wait-until (lambda () (> (mac-tb-cur-h) 0)))
  (mac-tb-toggle-snap "initial")
  (push (format "BINDING=%S" (key-binding [ns-toggle-toolbar])) mac-tb-toggle-rows)
  ;; Drive real AppKit `neomacsToggleToolBar:` -> `NativeToolBarToggle` -> `[ns-toggle-toolbar]`.
  (let ((r (mac-tb-ctl-rpc "toggle_toolbar 0")))
    (unless (string-prefix-p "OK " r)
      (error "toggle_toolbar 1 failed: %s" r)))
  (setq mac-tb-toggle-deadline (+ (float-time) 5.0))
  (run-at-time 0.02 nil #'mac-tb-toggle-step2))

(defun mac-tb-toggle-step2 ()
  (if (or (= (mac-tb-cur-h) 0) (> (float-time) mac-tb-toggle-deadline))
      (progn
        (mac-tb-toggle-snap "after-off")
        (let ((r (mac-tb-ctl-rpc "toggle_toolbar 0")))
          (unless (string-prefix-p "OK " r)
            (error "toggle_toolbar 2 failed: %s" r)))
        (setq mac-tb-toggle-deadline (+ (float-time) 5.0))
        (run-at-time 0.02 nil #'mac-tb-toggle-step3))
    (run-at-time 0.02 nil #'mac-tb-toggle-step2)))

(defun mac-tb-toggle-step3 ()
  (if (or (> (mac-tb-cur-h) 0) (> (float-time) mac-tb-toggle-deadline))
      (progn
        (mac-tb-toggle-snap "after-on")
        (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
          (dolist (line (nreverse mac-tb-toggle-rows)) (insert line "\n"))
          (insert "MAC-TB-PASS\n"))
        (kill-emacs 0))
    (run-at-time 0.02 nil #'mac-tb-toggle-step3)))

(run-at-time 0 nil #'mac-tb-toggle-step1)
"#;

#[cfg(feature = "gui-test-control")]
#[test]
fn macos_tool_bar_toggle_toolbar_event_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let base = root.join(format!(
        "target/neomacs-gui-tests/macos-tool-bar-toggle-{}",
        std::process::id()
    ));
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neomacs_bin = neo_binary(&root);
    let ctl_dir = base.join("ctl");
    fs::create_dir_all(&ctl_dir).expect("ctl dir");

    let gnu_raw = run_emacs_probe(
        &root,
        &base.join("gnu"),
        "macos-tb-toggle-gnu",
        &oracle.executable_path(),
        TOGGLE_GNU_EL,
        &[],
    );
    let neo_raw = run_emacs_probe(
        &root,
        &base.join("neo"),
        "macos-tb-toggle-neo",
        &neomacs_bin,
        TOGGLE_NEO_EL,
        &[(
            "NEOMACS_MACOS_TOOLBAR_TEST_CONTROL",
            ctl_dir.to_string_lossy().into_owned(),
        )],
    );

    assert_eq!(
        neo_raw, gnu_raw,
        "ns-toggle-toolbar behavior diverged:\nGNU:\n{gnu_raw}\nNeo:\n{neo_raw}"
    );
    assert!(neo_raw.contains("BINDING=ns-toggle-toolbar"), "{neo_raw}");
    assert!(
        neo_raw.contains("TOG after-off lines=0 ext=nil tb=0 title=32"),
        "{neo_raw}"
    );
    assert!(
        neo_raw.contains("TOG after-on lines=1 ext=t tb=20 title=32"),
        "{neo_raw}"
    );
}

// ============================================================================
// 5. Two-frame isolation + stale-generation rejection (must not switch-frame)
// ============================================================================

#[cfg(feature = "gui-test-control")]
const TWO_FRAME_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(run-at-time 22 nil (lambda () (kill-emacs 1)))

(defvar mac-tb-ctl-dir (getenv "NEOMACS_MACOS_TOOLBAR_TEST_CONTROL"))
(defvar mac-tb-hits nil)
(defvar mac-tb-frame-a nil)
(defvar mac-tb-frame-b nil)
(defvar mac-tb-id-a nil)
(defvar mac-tb-id-b nil)
(defvar mac-tb-gen-a1 nil)
(defvar mac-tb-xpm (expand-file-name "images/new.xpm" data-directory))
(defvar mac-tb-log nil)
(defvar mac-tb-two-deadline 0.0)
(defvar mac-tb-saw-switch-frame nil)

(defun mac-tb-ctl-rpc (cmd)
  (let ((cmd-file (expand-file-name "cmd" mac-tb-ctl-dir))
        (resp-file (expand-file-name "resp" mac-tb-ctl-dir))
        (deadline (+ (float-time) 5.0))
        (reply nil))
    (when (file-exists-p resp-file) (delete-file resp-file))
    (with-temp-file cmd-file (insert cmd "\n"))
    (while (and (not reply) (< (float-time) deadline))
      (accept-process-output nil 0.02)
      (when (file-exists-p resp-file)
        (setq reply (with-temp-buffer
                      (insert-file-contents resp-file)
                      (buffer-string)))
        (delete-file resp-file)))
    (or reply "ERR timeout")))

(defun mac-tb-wait-until (pred &optional timeout)
  (let ((deadline (+ (float-time) (or timeout 5.0))))
    (while (and (not (funcall pred)) (< (float-time) deadline))
      (redisplay)
      (accept-process-output nil 0.02))
    (funcall pred)))

(defun mac-tb-make-map (key label fn)
  (let ((m (make-sparse-keymap)))
    (define-key m (vector key)
      `(menu-item ,label ,fn :image (image :type xpm :file ,mac-tb-xpm)))
    m))

(defun mac-tb-hit-a1 () (interactive) (push 'a1 mac-tb-hits))
(defun mac-tb-hit-a2 () (interactive) (push 'a2 mac-tb-hits))
(defun mac-tb-hit-b1 () (interactive) (push 'b1 mac-tb-hits))

(defun mac-tb-parse-header (insp)
  (when (string-match "FRAME id=\\([0-9]+\\) attached=\\([a-z]+\\) visible=\\([a-z]+\\) gen=\\([0-9]+\\)" insp)
    (list (match-string 1 insp) (match-string 2 insp) (match-string 3 insp) (match-string 4 insp))))

(defun mac-tb-two-step1 ()
  (setq mac-tb-frame-a (selected-frame))
  (let ((buf-a (get-buffer-create "*tb-frame-a*"))
        (buf-b (get-buffer-create "*tb-frame-b*")))
    (with-current-buffer buf-a
      (setq-local tool-bar-map (mac-tb-make-map 'tb-a1 "A1" #'mac-tb-hit-a1)))
    (switch-to-buffer buf-a)
    (setq mac-tb-frame-b (make-frame '((width . 50) (height . 20) (tool-bar-lines . 1))))
    (with-selected-frame mac-tb-frame-b
      (with-current-buffer buf-b
        (setq-local tool-bar-map (mac-tb-make-map 'tb-b1 "B1" #'mac-tb-hit-b1)))
      (switch-to-buffer buf-b))
    (force-mode-line-update t)
    (redisplay t)
    (let ((frames-resp "")
          (insp-a "")
          (insp-b ""))
      (mac-tb-wait-until
       (lambda ()
         (setq frames-resp (string-trim (mac-tb-ctl-rpc "list_frames")))
         (let* ((ids (cdr (split-string frames-resp)))
                (ia (mac-tb-ctl-rpc "inspect 0"))
                (ha (mac-tb-parse-header ia))
                (id-a (nth 0 ha))
                (id-b (car (seq-remove (lambda (id) (equal id id-a)) ids))))
           (setq insp-a ia)
           (when (and id-a id-b (string-match-p "\ttb-a1\t" ia))
             (setq insp-b (mac-tb-ctl-rpc (format "inspect %s" id-b)))
             (string-match-p "\ttb-b1\t" insp-b)))))
      (let* ((frame-ids (cdr (split-string frames-resp)))
             (hdr-a (mac-tb-parse-header insp-a)))
        (setq mac-tb-id-a (nth 0 hdr-a))
        (setq mac-tb-id-b (car (seq-remove (lambda (id) (equal id mac-tb-id-a)) frame-ids)))
        (setq mac-tb-gen-a1 (nth 3 hdr-a))
        (push (format "FRAMES-LIST=%s" frames-resp) mac-tb-log)
        (push (format "INSP-A1 %s" (replace-regexp-in-string "\n" " | " insp-a)) mac-tb-log)
        (push (format "INSP-B1 %s" (replace-regexp-in-string "\n" " | " insp-b)) mac-tb-log)
        ;; Rebuild frame B, then rebuild frame A so frame A's generation advances.
        (with-selected-frame mac-tb-frame-b
          (with-current-buffer (get-buffer "*tb-frame-b*")
            (setq-local tool-bar-map (mac-tb-make-map 'tb-b1 "B1-rebuilt" #'mac-tb-hit-b1))))
        (with-selected-frame mac-tb-frame-a
          (with-current-buffer (get-buffer "*tb-frame-a*")
            (setq-local tool-bar-map (mac-tb-make-map 'tb-a2 "A2" #'mac-tb-hit-a2))))
        (force-mode-line-update t)
        (redisplay t)
        (let ((insp-a2 "")
              (insp-b2 ""))
          (mac-tb-wait-until
           (lambda ()
             (setq insp-a2 (mac-tb-ctl-rpc (format "inspect %s" mac-tb-id-a)))
             (setq insp-b2 (mac-tb-ctl-rpc (format "inspect %s" mac-tb-id-b)))
             (and (string-match-p "\ttb-a2\tA2\t" insp-a2)
                  (string-match-p "\ttb-b1\tB1 Rebuilt\tB1-rebuilt\t" insp-b2))))
          (let ((hdr-a2 (mac-tb-parse-header insp-a2)))
            (push (format "INSP-A2 %s" (replace-regexp-in-string "\n" " | " insp-a2)) mac-tb-log)
            (push (format "INSP-B2 %s" (replace-regexp-in-string "\n" " | " insp-b2)) mac-tb-log)
            (push (format "GEN-BUMPED %s->%s" mac-tb-gen-a1 (nth 3 hdr-a2)) mac-tb-log)
            ;; Select frame B, then send a stale-generation click for frame A:
            ;; it must be rejected BEFORE routing, so neither `handle-switch-frame`
            ;; nor any command runs.
            (select-frame mac-tb-frame-b)
            (setq mac-tb-saw-switch-frame nil)
            (add-hook 'pre-command-hook
                      (lambda ()
                        (when (eq this-command 'handle-switch-frame)
                          (setq mac-tb-saw-switch-frame t))))
            (push (format "STALE=%s"
                          (mac-tb-ctl-rpc (format "click_stale %s %s 1" mac-tb-id-a mac-tb-gen-a1)))
                  mac-tb-log)
            ;; Queue a live click on frame B right after the stale click on frame A
            ;; as a causal fence: once `b1` executes, the stale click has already
            ;; been processed by the command loop.
            (push (format "LIVE-B1=%s" (mac-tb-ctl-rpc (format "click %s tb-b1" mac-tb-id-b))) mac-tb-log)
            (setq mac-tb-two-deadline (+ (float-time) 5.0))
            (run-at-time 0.02 nil #'mac-tb-two-step2)))))))

(defun mac-tb-two-step2 ()
  (if (or (memq 'b1 mac-tb-hits) (> (float-time) mac-tb-two-deadline))
      (progn
        (push (format "SAW-SWITCH-FRAME-ON-STALE=%s" (if mac-tb-saw-switch-frame "t" "nil"))
              mac-tb-log)
        (push (format "FRAME-AFTER-STALE=%s"
                      (if (eq (selected-frame) mac-tb-frame-b) "frame-b" "other"))
              mac-tb-log)
        (push (format "HITS-AFTER-STALE-AND-B1=%S" (reverse mac-tb-hits)) mac-tb-log)
        ;; Now click the live A2 button on frame A.
        (push (format "LIVE-A2=%s" (mac-tb-ctl-rpc (format "click %s tb-a2" mac-tb-id-a))) mac-tb-log)
        (setq mac-tb-two-deadline (+ (float-time) 5.0))
        (run-at-time 0.02 nil #'mac-tb-two-step3))
    (run-at-time 0.02 nil #'mac-tb-two-step2)))

(defun mac-tb-two-step3 ()
  (if (or (memq 'a2 mac-tb-hits) (> (float-time) mac-tb-two-deadline))
      (progn
        (push (format "HITS-FINAL=%S" (nreverse mac-tb-hits)) mac-tb-log)
        (when (frame-live-p mac-tb-frame-b) (delete-frame mac-tb-frame-b))
        (with-temp-file (getenv "NEOMACS_MAC_TB_RESULT")
          (dolist (line (nreverse mac-tb-log)) (insert line "\n"))
          (insert "MAC-TB-PASS\n"))
        (kill-emacs 0))
    (run-at-time 0.02 nil #'mac-tb-two-step3)))

(run-at-time 0 nil #'mac-tb-two-step1)
"#;

#[cfg(feature = "gui-test-control")]
#[test]
fn macos_tool_bar_two_frames_and_stale_generation_rejected() {
    let root = neomacs_infra::workspace_root();
    let base = root.join(format!(
        "target/neomacs-gui-tests/macos-tool-bar-two-frames-{}",
        std::process::id()
    ));
    let neomacs_bin = neo_binary(&root);
    let ctl_dir = base.join("ctl");
    fs::create_dir_all(&ctl_dir).expect("ctl dir");

    let raw = run_emacs_probe(
        &root,
        &base.join("neo"),
        "macos-tb-two-frames",
        &neomacs_bin,
        TWO_FRAME_EL,
        &[(
            "NEOMACS_MACOS_TOOLBAR_TEST_CONTROL",
            ctl_dir.to_string_lossy().into_owned(),
        )],
    );

    assert!(
        raw.contains("\ttb-a1\tA1\t"),
        "frame A1 item missing:\n{raw}"
    );
    assert!(
        raw.contains("\ttb-b1\tB1\t"),
        "frame B1 separate NSToolbar missing:\n{raw}"
    );
    assert!(
        raw.contains("\ttb-a2\tA2\t"),
        "frame A2 rebuilt item missing:\n{raw}"
    );
    assert!(
        raw.contains("\ttb-b1\tB1 Rebuilt\tB1-rebuilt\t"),
        "frame B2 rebuilt item missing:\n{raw}"
    );
    assert!(raw.contains("STALE=OK stale-dispatched "), "{raw}");
    assert!(
        raw.contains("SAW-SWITCH-FRAME-ON-STALE=nil"),
        "stale click on frame A must not raise handle-switch-frame:\n{raw}"
    );
    assert!(
        raw.contains("FRAME-AFTER-STALE=frame-b"),
        "stale click on frame A must not switch-frame away from frame B:\n{raw}"
    );
    assert!(
        raw.contains("HITS-AFTER-STALE-AND-B1=(b1)"),
        "stale-generation click must be rejected while live B1 runs:\n{raw}"
    );
    assert!(raw.contains("LIVE-A2=OK clicked "), "{raw}");
    assert!(raw.contains("LIVE-B1=OK clicked "), "{raw}");
    assert!(
        raw.contains("HITS-FINAL=(b1 a2)"),
        "live clicks on frame B and frame A must execute independently:\n{raw}"
    );
}

/// Scratch label from the caller's artifact name. The owned scratch directory
/// replaces the shared `target/` artifact path, so concurrent runs never
/// share or delete each other's artifacts.
fn scratch_label(artifacts: &Path) -> String {
    let name = artifacts
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "artifacts".to_owned());
    format!("gui-{name}")
}
