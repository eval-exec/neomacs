//! macOS `move-frame-functions` parity against GNU Emacs 31.1 (`macos-ns`).
//!
//! GNU Emacs 31.1 contract (`src/nsterm.m:8185-8213`, `8832-8839`):
//! - `[EmacsView updateFramePosition]` always updates `emacsframe->left_pos`
//!   and `emacsframe->top_pos` from `[win frame]`, but only queues
//!   `MOVE_FRAME_EVENT` (`(move-frame (FRAME))` -> `move-frame-functions`)
//!   when `emacs_event != NULL` (i.e. inside `[NSApp run]` for external/user
//!   moves).
//! - Programmatic Lisp/timer-driven geometry mutations (`set-frame-position`,
//!   including macOS menu-bar clamping, `(set-frame-parameter nil 'fullscreen
//!   'maximized)` / `nil`, and `set-frame-size`) update `(frame-position)` and
//!   `fullscreen` state without firing `move-frame-functions`.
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
(defvar mac-mf-moves 0)
(defvar mac-mf-log nil)
(add-hook 'move-frame-functions
          (lambda (_frame)
            (setq mac-mf-moves (1+ mac-mf-moves))))

(defun mac-mf-snap (tag)
  (let ((pos (frame-position))
        (fs (frame-parameter nil 'fullscreen)))
    (push (format "STEP %s %d %d %d %d %s %d"
                  tag
                  (car pos)
                  (cdr pos)
                  (frame-pixel-width)
                  (frame-pixel-height)
                  (if fs (symbol-name fs) "nil")
                  mac-mf-moves)
          mac-mf-log)))

(defun mac-mf-run ()
  (condition-case err
      (progn
        (mac-mf-snap "start")
        (set-frame-position nil 180 140)
        (sit-for 0.3)
        (mac-mf-snap "after-set-pos")
        ;; Requesting top=0 triggers macOS menu-bar clamping on AppKit.
        (set-frame-position nil 180 0)
        (sit-for 0.3)
        (mac-mf-snap "after-clamped-pos")
        (set-frame-parameter nil 'fullscreen 'maximized)
        (sit-for 0.4)
        (mac-mf-snap "after-maximize")
        (set-frame-parameter nil 'fullscreen nil)
        (sit-for 0.4)
        (mac-mf-snap "after-unmaximize")
        (set-frame-size nil 90 32)
        (sit-for 0.3)
        (mac-mf-snap "after-set-size")
        ;; Screens can have different scales; the count must not depend on it.
        (dolist (screen (cdr (display-monitor-attributes-list)))
          (let ((area (cdr (assq 'geometry screen))))
            (set-frame-position nil (+ (nth 0 area) 100) (+ (nth 1 area) 100))
            (sit-for 0.5)
            (mac-mf-snap "other-screen")
            (set-frame-position nil 180 140)
            (sit-for 0.5)
            (mac-mf-snap "main-screen")))
        (with-temp-file (getenv "NEOMACS_MAC_MOVE_RESULT")
          (dolist (line (nreverse mac-mf-log))
            (insert line "\n"))
          (insert "MAC-MOVE-PASS\n")))
    (error
     (with-temp-file (getenv "NEOMACS_MAC_MOVE_RESULT")
       (insert (format "ERR %S\n" err)))))
  (kill-emacs 0))

(run-at-time 0.5 nil #'mac-mf-run)
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
struct MoveStep {
    tag: String,
    left: i64,
    top: i64,
    width: i64,
    height: i64,
    fullscreen: String,
    moves: i64,
}

fn parse(output: &str) -> Vec<MoveStep> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("STEP "))
        .map(|record| {
            let fields: Vec<&str> = record.split_whitespace().collect();
            assert_eq!(fields.len(), 7, "malformed STEP record: {record}");
            MoveStep {
                tag: fields[0].to_owned(),
                left: fields[1].parse().expect("left"),
                top: fields[2].parse().expect("top"),
                width: fields[3].parse().expect("width"),
                height: fields[4].parse().expect("height"),
                fullscreen: fields[5].to_owned(),
                moves: fields[6].parse().expect("moves"),
            }
        })
        .collect()
}

fn observe(
    root: &Path,
    artifacts: &neomacs_gui_tests::TestScratchDir,
    binary: &Path,
) -> (Vec<MoveStep>, String) {
    let dir = artifacts;
    let script = dir.join("probe.el");
    let result_path = dir.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write macOS move-frame probe");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        dir,
        GuiScenario::new("macos-move-frame-functions", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_MAC_MOVE_RESULT",
        result_path.to_string_lossy().into_owned(),
    );
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("MAC-MOVE-PASS"), "{context}");
    (parse(&output), output)
}

fn neo_binary(root: &Path) -> PathBuf {
    neomacs_test_env::neomacs_binary_path(root)
}

#[test]
fn macos_programmatic_moves_and_maximize_do_not_fire_move_frame_functions_like_gnu() {
    let root = neomacs_infra::workspace_root();
    let gnu_artifacts = neomacs_gui_tests::TestScratchDir::new("macos-move-frame-gnu")
        .expect("create owned GNU scratch");
    let neo_artifacts = neomacs_gui_tests::TestScratchDir::new("macos-move-frame-neo")
        .expect("create owned Neo scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let neo = neo_binary(&root);

    let (gnu, gnu_out) = observe(&root, &gnu_artifacts, &oracle.executable_path());
    let (actual, neo_out) = observe(&root, &neo_artifacts, &neo);
    // Two more rows for every screen besides the main one.
    assert!(gnu.len() >= 6, "GNU output:\n{gnu_out}");
    assert_eq!(actual.len(), gnu.len(), "Neomacs output:\n{neo_out}");

    for (g, a) in gnu.iter().zip(actual.iter()) {
        assert_eq!(a.tag, g.tag);
        assert_eq!(
            a.moves, g.moves,
            "move-frame-functions count diverged at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.moves, 0,
            "programmatic {} must not fire move-frame-functions on macOS:\n{neo_out}",
            a.tag
        );
        assert_eq!(
            a.fullscreen, g.fullscreen,
            "fullscreen state diverged at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
    }

    // Row 0 (`start`) initial coordinates depend on macOS WM placement (e.g.,
    // 661x130 vs 664x132 due to slight initial frame pixel size differences)
    // and are intentionally excluded from exact coordinate equality.
    //
    // Rows 1..=2 (`after-set-pos` and `after-clamped-pos`): native position
    // must match GNU on both explicit placement and AppKit menu-bar clamping.
    assert_eq!((actual[1].left, actual[1].top), (gnu[1].left, gnu[1].top));
    assert_eq!((actual[1].left, actual[1].top), (180, 140));
    assert_eq!((actual[2].left, actual[2].top), (gnu[2].left, gnu[2].top));
    assert_eq!(actual[2].left, 180);
    assert!(
        actual[2].top > 0,
        "clamped top=0 must still sync native AppKit menu-bar offset:\n{neo_out}"
    );

    // Row 3 (`after-maximize`): programmatic maximize must actually apply on
    // macOS without waiting for an unrelated subsequent event to wake
    // `ControlFlow::Wait` (winit `MainRunLoop::queue_closure` calls
    // `CFRunLoopPerformBlock` without `CFRunLoopWakeUp`).
    //
    // DELIBERATE DIVERGENCE from GNU 31.1 `src/nsterm.m:10351-10353`: GNU
    // `[EmacsWindow zoom:]` reads `[win frame]` in `windowWillResize:` ->
    // `windowDidMove:` BEFORE `[self setFrame:sr display:NO]` and omits the
    // `[self adjustEmacsFrameRect]` workaround GNU added for fullscreen and
    // key-focus (`bug#71912`), leaving GNU's `left_pos`/`top_pos` one zoom
    // behind (reporting impossible off-screen `outer-edges` while maximized
    // and `(0, 30)` after unmaximize until focus/drag). Neomacs deliberately
    // reports the true settled NSWindow origin: `(0, actual[2].top)` while
    // maximized and `(180, actual[2].top)` after unmaximize.
    assert_eq!(
        (actual[3].left, actual[3].top),
        (0, actual[2].top),
        "after-maximize must settle at native maximized origin (0, menu_bar_top):\n{neo_out}"
    );
    assert!(
        actual[3].width > actual[2].width && actual[3].height > actual[2].height,
        "after-maximize must grow native frame size without waiting for another event:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}"
    );
    assert!(
        actual[3].width >= gnu[3].width - 64,
        "after-maximize width should match maximized display width:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}"
    );

    // Rows 4..=5 (`after-unmaximize` and `after-set-size`): `top` matches GNU,
    // while `left` reports Neomacs's true restored NSWindow origin `180`
    // (deliberate divergence from GNU `nsterm.m:10353`'s 1-zoom lag above),
    // and `after-unmaximize` restores the pre-maximize pixel size.
    assert_eq!(
        (actual[4].width, actual[4].height),
        (actual[2].width, actual[2].height),
        "after-unmaximize must restore pre-maximize size:\n{neo_out}"
    );
    for idx in [4, 5] {
        assert_eq!(
            actual[idx].top, gnu[idx].top,
            "top diverged at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            actual[idx].tag
        );
        assert_eq!(
            (actual[idx].left, actual[idx].top),
            (180, actual[2].top),
            "Neomacs must restore the pre-maximize origin at {}:\n{neo_out}",
            actual[idx].tag
        );
    }

    // Moves between screens settle where they were asked to.
    for (g, a) in gnu.iter().zip(&actual).skip(6) {
        assert_eq!(
            (a.left, a.top),
            (g.left, g.top),
            "position diverged at {}:\nGNU:\n{gnu_out}\nNeomacs:\n{neo_out}",
            a.tag
        );
    }
}
