#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! #612: Scrolling a 999-line unique-CJK buffer with `hl-line-mode`,
//! `line-spacing 0.2`, `cursor-type nil`, and `space :align-to` must not
//! regress into per-character full-catalog font scans or per-character
//! `FT_New_Face` metric probes, and must preserve GNU Emacs `font-at`
//! selection across revealed CJK characters (including fallback reuse after
//! opening a variable-font named instance).
//!
//! Generates the 999-line CJK list buffer directly in code (no committed
//! fixture) and compares live GNU Emacs 31.1 against Neomacs on Linux X11
//! under a hard timeout:
//! 1. `cjk_scroll_redisplay_stays_bounded_against_gnu_gui_x11`: runs under the
//!    caller's font environment (both full system fonts and minimal CI
//!    `FONTCONFIG_FILE`), verifying `font-at` reuse/nil parity and bounding
//!    cold-scroll **median** relative to same-run steady-state scroll median
//!    and GNU's cold-scroll median (no `max` assertions and no absolute floor).
//! 2. `vf_fallback_reuse_font_at_matches_gnu_gui_x11`: pins a hermetic
//!    `FONTCONFIG_FILE` with `Hack` (frame monospace Regular/Bold/Italic),
//!    `DejaVu Sans Mono Bold Oblique` (higher-scoring `'bold-italic` fallback
//!    `Y` covering `U+1D02` only), and `Noto Sans` variable font (upright
//!    non-default `wght=700` bold named instance `X` covering both `U+1D00`
//!    and `U+1D02`). Proves on live GNU Emacs 31.1 and Neomacs that `Y` wins
//!    fresh selection for `U+1D02` alone, while opening `X` on `U+1D00` first
//!    causes `U+1D02` to reuse `X` via `opened_font_has_char` instead of
//!    falling back to `Y`.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const BENCH_EL: &str = r##";;; -*- lexical-binding: t -*-
(require 'hl-line)
(defface gh612-title-face '((t :inherit default)) "Title face")
(defface gh612-muted-face '((t :inherit shadow)) "Muted face")
(defface gh612-dot-face '((t :foreground "#22c55e")) "Dot face")
(defface gh612-header-face '((t :weight bold :height 1.1)) "Header face")

(defun gh612-unique-cjk (line-idx)
  (let ((chars nil))
    (dotimes (k 12)
      (push (+ #x4e00 (% (+ (* line-idx 12) k) 4000)) chars))
    (concat (format "任务%03d " line-idx) (apply #'string (nreverse chars)))))

(defun gh612-median (xs)
  (let* ((s (sort (copy-sequence xs) #'<))
         (n (length s)))
    (if (= n 0) 0.0 (nth (/ n 2) s))))

(defun gh612-font-family-at (pos)
  ;; `internal-char-font` returns `(FONT-OBJECT . GLYPH-CODE)` when the char
  ;; is covered and `nil` when uncovered in both GNU Emacs 31.1 and Neomacs.
  (let ((f (car-safe (ignore-errors (internal-char-font pos)))))
    (if (fontp f)
        (format "%s:%s"
                (or (font-get f :family) "unknown")
                (or (font-get f :weight) "unknown"))
      "nil")))

(defun gh612-sample-line-cjk-pos (line-num)
  (save-excursion
    (goto-char (point-min))
    (forward-line line-num)
    (let ((eol (line-end-position))
          (found nil))
      (while (and (< (point) eol) (not found))
        (let ((ch (char-after)))
          (when (and ch (>= ch #x4e00) (<= ch #x9fff))
            (setq found (point))))
        (forward-char 1))
      found)))

(defun gh612-run ()
  (let* ((buf (get-buffer-create "*gh612-cjk*"))
         (other (get-buffer-create "*gh612-other*"))
         (out (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (with-current-buffer other
      (let ((inhibit-read-only t))
        (erase-buffer)
        (special-mode)
        (dotimes (i 120)
          (insert (format "Pane 2 detail line %03d: status ok\n" i)))
        (goto-char (point-min))))
    (with-current-buffer buf
      (let ((inhibit-read-only t))
        (erase-buffer)
        (special-mode)
        (setq buffer-read-only t truncate-lines t cursor-type nil)
        (setq-local line-spacing 0.2)
        (insert (propertize "Sessions" 'face 'gh612-header-face) "\n"
                (propertize (make-string 50 ?─) 'face 'gh612-muted-face) "\n\n")
        (dotimes (i 999)
          (let* ((start (point))
                 (title (gh612-unique-cjk i))
                 (pad-len (max 0 (- 46 (string-width title))))
                 (padded (concat title (make-string pad-len ?\s)))
                 (detail (format "%dm" (1+ (% i 59)))))
            (insert "  "
                    (propertize "●" 'face 'gh612-dot-face) " "
                    (propertize padded 'face 'gh612-title-face)
                    (propertize " " 'display '(space :align-to 52))
                    (propertize detail 'face 'gh612-muted-face))
            (put-text-property start (point) 'gh612-row-id (format "sess-%03d" i))
            (insert "\n")))
        (goto-char (point-min))
        (forward-line 3)
        (hl-line-mode 1)
        (when (overlayp hl-line-overlay) (hl-line-move hl-line-overlay))))
    (delete-other-windows)
    (switch-to-buffer buf)
    (let ((w2 (split-window-right)))
      (set-window-buffer w2 other)
      (let ((w3 (split-window w2 nil 'below)))
        (set-window-buffer w3 (get-buffer-create "*scratch*"))))
    (set-frame-size (selected-frame) 1792 975 t)
    (let ((t0 (float-time))
          (init-ms 0.0)
          (cold-scroll-redisp nil)
          (steady-scroll-redisp nil)
          (stay-redisp nil)
          (font-samples nil))
      (redisplay t)
      (setq init-ms (* 1000.0 (- (float-time) t0)))
      ;; Sample a CJK character visible in the initial viewport.
      (let ((p (gh612-sample-line-cjk-pos 5)))
        (when p (push (cons 5 (gh612-font-family-at p)) font-samples)))
      ;; Pass 1 (cold): 240 next-line steps revealing brand-new unique CJK lines.
      (dotimes (step 240)
        (let* ((ws-before (window-start))
               (_ (run-hooks 'pre-command-hook))
               (this-command 'next-line)
               (_ (ignore-errors (next-line 1)))
               (_ (run-hooks 'post-command-hook))
               (t2 (float-time))
               (_ (redisplay t))
               (t3 (float-time))
               (ws-after (window-start))
               (red-ms (* 1000.0 (- t3 t2)))
               (scrolled (/= ws-before ws-after)))
          (when (>= step 4)
            (if scrolled
                (push red-ms cold-scroll-redisp)
              (push red-ms stay-redisp)))
          (when (memq step '(65 130 205))
            (let* ((ln (+ 3 step))
                   (p (gh612-sample-line-cjk-pos ln)))
              (when p (push (cons ln (gh612-font-family-at p)) font-samples))))))
      ;; Pass 2 (steady-state): return to top and re-scroll the exact same 240
      ;; already-seen CJK lines in the same run.
      (goto-char (point-min))
      (forward-line 3)
      (set-window-start (selected-window) (point-min))
      (when (overlayp hl-line-overlay) (hl-line-move hl-line-overlay))
      (redisplay t)
      (dotimes (step 240)
        (let* ((ws-before (window-start))
               (_ (run-hooks 'pre-command-hook))
               (this-command 'next-line)
               (_ (ignore-errors (next-line 1)))
               (_ (run-hooks 'post-command-hook))
               (t2 (float-time))
               (_ (redisplay t))
               (t3 (float-time))
               (ws-after (window-start))
               (red-ms (* 1000.0 (- t3 t2)))
               (scrolled (/= ws-before ws-after)))
          (when (and (>= step 4) scrolled)
            (push red-ms steady-scroll-redisp))))
      (with-temp-file out
        (insert (format "CJK-SCROLL-METRICS %.2f %d %.2f %d %.2f %d %.2f\n"
                        init-ms
                        (length cold-scroll-redisp)
                        (gh612-median cold-scroll-redisp)
                        (length steady-scroll-redisp)
                        (gh612-median steady-scroll-redisp)
                        (length stay-redisp)
                        (gh612-median stay-redisp)))
        (dolist (entry (nreverse font-samples))
          (insert (format "FONT-AT %d %s\n" (car entry) (cdr entry))))
        (insert "COMMIT-EDITING-PASS\n")))))

(run-with-timer
 0.2 nil
 (lambda ()
   (unwind-protect
       (condition-case err (gh612-run)
         (error
          (with-temp-file (getenv "NEOMACS_COMMIT_RESULT_FILE")
            (insert (format "ERROR: %S\n" err)))))
     (kill-emacs 0))))
"##;

#[derive(Clone, Debug)]
struct BenchMetrics {
    initial_ms: f64,
    cold_scroll_count: usize,
    cold_scroll_med_ms: f64,
    steady_scroll_count: usize,
    steady_scroll_med_ms: f64,
    stay_count: usize,
    stay_med_ms: f64,
    font_at_samples: Vec<(usize, String)>,
}

fn parse_metrics(output: &str) -> BenchMetrics {
    let line = output
        .lines()
        .find_map(|line| line.strip_prefix("CJK-SCROLL-METRICS "))
        .unwrap_or_else(|| panic!("missing CJK-SCROLL-METRICS line in:\n{output}"));
    let fields: Vec<&str> = line.split_whitespace().collect();
    let [init, cc, cmed, sc, smed, nc, nmed] = fields[..] else {
        panic!("malformed CJK-SCROLL-METRICS line: {line}");
    };
    let font_at_samples = output
        .lines()
        .filter_map(|line| line.strip_prefix("FONT-AT "))
        .map(|rest| {
            let mut parts = rest.splitn(2, ' ');
            let line_no: usize = parts.next().unwrap().parse().unwrap();
            let family = parts.next().unwrap_or("").to_owned();
            (line_no, family)
        })
        .collect();
    BenchMetrics {
        initial_ms: init.parse().unwrap(),
        cold_scroll_count: cc.parse().unwrap(),
        cold_scroll_med_ms: cmed.parse().unwrap(),
        steady_scroll_count: sc.parse().unwrap(),
        steady_scroll_med_ms: smed.parse().unwrap(),
        stay_count: nc.parse().unwrap(),
        stay_med_ms: nmed.parse().unwrap(),
        font_at_samples,
    }
}

fn neo_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: &Path,
    session_env: &[(String, String)],
    fontconfig_override: Option<&Path>,
) -> (BenchMetrics, String) {
    fs::create_dir_all(artifacts).unwrap();
    let script_path = artifacts.join("cjk-scroll-oracle.el");
    fs::write(&script_path, BENCH_EL).unwrap();
    let result_path = artifacts.join("probe-result.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        artifacts,
        GuiScenario::new("cjk-scroll-font-has-char", &script_path),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script_path.display().to_string(),
    ])
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("RUST_LOG", "warn")
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    if let Some(fc) = fontconfig_override {
        plan = plan.with_env("FONTCONFIG_FILE", fc.to_string_lossy().into_owned());
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(45)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
    assert!(!result.timed_out, "GUI CJK scroll timed out:\n{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("COMMIT-EDITING-PASS"), "{context}");
    (parse_metrics(&output), output)
}

fn assert_median_bounds(gnu: &BenchMetrics, neo: &BenchMetrics) {
    assert!(
        gnu.cold_scroll_count >= 3 && neo.cold_scroll_count >= 3 && neo.steady_scroll_count >= 3,
        "expected >= 3 cold and steady-state scroll steps; gnu={gnu:?} neo={neo:?}"
    );
    assert!(
        neo.stay_count >= 150,
        "expected >= 150 non-scrolling steps; gnu={gnu:?} neo={neo:?}"
    );

    // Median-only relative performance bounds (no `max` assertions and no
    // absolute ms floor): cold scroll median (unseen CJK chars) must stay
    // bounded relative to both the same run's steady-state scroll median
    // and GNU's cold scroll median. One-time cold FreeType/shaper probing on
    // ~550 newly revealed CJK chars runs ~10x steady-state on Linux system
    // fonts (~4x GNU), whereas a per-char full-catalog scan inflates the
    // cold/steady ratio to >100x even on minimal CI font catalogs.
    let relative_steady_budget_ms = neo.steady_scroll_med_ms.max(1.0) * 25.0;
    let relative_gnu_budget_ms = gnu.cold_scroll_med_ms.max(1.0) * 10.0;
    let stay_budget_ms = gnu.stay_med_ms.max(1.0) * 4.0;
    let initial_budget_ms = gnu.initial_ms.max(1.0) * 5.0;

    assert!(
        neo.cold_scroll_med_ms <= relative_steady_budget_ms,
        "cold scroll median ({:.2}ms) exceeded 25x same-run steady-state scroll median ({:.2}ms): gnu={gnu:?} neo={neo:?}",
        neo.cold_scroll_med_ms,
        neo.steady_scroll_med_ms
    );
    assert!(
        neo.cold_scroll_med_ms <= relative_gnu_budget_ms,
        "cold scroll median ({:.2}ms) exceeded 10x GNU cold scroll median ({:.2}ms): gnu={gnu:?} neo={neo:?}",
        neo.cold_scroll_med_ms,
        gnu.cold_scroll_med_ms
    );
    assert!(
        neo.stay_med_ms <= stay_budget_ms,
        "stay-step median ({:.2}ms) exceeded 4x GNU stay median ({:.2}ms): gnu={gnu:?} neo={neo:?}",
        neo.stay_med_ms,
        gnu.stay_med_ms
    );
    assert!(
        neo.initial_ms <= initial_budget_ms,
        "initial redisplay ({:.2}ms) exceeded 5x GNU initial redisplay ({:.2}ms): gnu={gnu:?} neo={neo:?}",
        neo.initial_ms,
        gnu.initial_ms
    );
}

#[test]
fn cjk_scroll_redisplay_stays_bounded_against_gnu_gui_x11() {
    let root = neomacs_infra::workspace_root();
    let gnu_dir = neomacs_test_env::TestScratchDir::new("gui-cjk-scroll-gnu")
        .expect("create owned GUI scratch");
    let neo_dir = neomacs_test_env::TestScratchDir::new("gui-cjk-scroll-neo")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = neo_binary(&root);

    let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&gnu_dir.join("session"))
        .unwrap();
    let (gnu, _) = observe(
        &root,
        &gnu_dir,
        &oracle.executable_path(),
        gnu_session.env(),
        None,
    );
    drop(gnu_session);

    let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&neo_dir.join("session"))
        .unwrap();
    let (neo, _) = observe(&root, &neo_dir, &neo, neo_session.env(), None);
    drop(neo_session);

    assert_eq!(
        gnu.font_at_samples.len(),
        4,
        "expected 4 sampled CJK font-at lines; gnu={gnu:?}"
    );
    assert_eq!(
        neo.font_at_samples.len(),
        4,
        "expected 4 sampled CJK font-at lines; neo={neo:?}"
    );

    // Under minimal Latin-only catalogs (`/tmp/ci-fonts.conf`), both GNU and
    // Neomacs must return `"nil"` for every sampled CJK char. Under full host
    // catalogs, both must resolve a CJK font and reuse the same opened font
    // across all scrolled viewports (line 5 == line 68 == line 133 == line 208).
    let gnu_is_nil = gnu.font_at_samples.iter().all(|(_, f)| f == "nil");
    if gnu_is_nil {
        assert_eq!(
            neo.font_at_samples, gnu.font_at_samples,
            "uncovered CJK font-at must match GNU nil: neo={:?} gnu={:?}",
            neo.font_at_samples, gnu.font_at_samples
        );
    } else {
        assert!(
            neo.font_at_samples.iter().all(|(_, f)| f != "nil"),
            "covered CJK font-at must resolve a font like GNU: neo={:?} gnu={:?}",
            neo.font_at_samples,
            gnu.font_at_samples
        );
        let first_neo = &neo.font_at_samples[0].1;
        assert!(
            neo.font_at_samples.iter().all(|(_, f)| f == first_neo),
            "revealed CJK chars must consistently reuse the opened fallback font: neo={:?}",
            neo.font_at_samples
        );
    }

    assert_median_bounds(&gnu, &neo);
}

/// Hermetic two-font GNU 31.1 VERIFY `font-at` oracle for variable-font
/// named-instance fallback reuse (`#612` / GNU `fontset_find_font` +
/// `font_has_char`):
/// - Frame default font: `Hack` (Regular/Bold/Italic) covers ASCII, neither
///   `U+1D00` (`ᴀ`) nor `U+1D02` (`ᴂ`).
/// - Font `Y`: `DejaVu Sans Mono Bold Oblique` covers `U+1D02` (`B`), does NOT
///   cover `U+1D00` (`A`), and strictly outscores upright `Noto Sans` on
///   `'bold-italic` fresh selection.
/// - VF `X`: `Noto Sans` variable font (non-default `wght=700` bold named
///   instance, upright only) covers BOTH `U+1D00` (`A`) and `U+1D02` (`B`).
///
/// Two fresh-session sub-probes distinguish genuine VF reuse from fresh
/// selection:
/// 1. `B-only` (`U+1D02` alone, `'bold-italic`): both GNU and Neomacs pick `Y`
///    (`DejaVu Sans Mono:bold:oblique`), proving `Y` outscores `X`.
/// 2. `A-then-B` (`U+1D00` then `U+1D02`, `'bold-italic`): `A` opens non-default
///    VF named instance `X` (`Noto Sans:bold:normal`), and `B` must **reuse**
///    VF `X` (matching GNU `font_has_char`) rather than falling through to `Y`.
#[test]
fn vf_fallback_reuse_font_at_matches_gnu_gui_x11() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-vf-fallback-reuse-font-at")
        .expect("create owned GUI scratch");
    let fonts_dir = artifacts.join("fonts");
    fs::create_dir_all(&fonts_dir).unwrap();

    let dejavu = neomacs_test_fonts::dejavu_2_37();
    for src in [
        neomacs_test_fonts::hack_regular_3_003(),
        neomacs_test_fonts::hack_bold_3_003(),
        neomacs_test_fonts::hack_italic_3_003(),
        dejavu.mono_bold_oblique(),
        neomacs_test_fonts::noto_sans_variable(),
    ] {
        let name = src.file_name().expect("font filename");
        fs::copy(src, fonts_dir.join(name)).unwrap();
    }
    let fc_path = artifacts.join("fonts.conf");
    fs::write(
        &fc_path,
        format!(
            "<?xml version=\"1.0\"?>\n\
             <!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n\
             <fontconfig>\n\
               <dir>{}</dir>\n\
               <cachedir>{}</cachedir>\n\
               <alias><family>monospace</family><prefer><family>Hack</family></prefer></alias>\n\
               <alias><family>sans-serif</family><prefer><family>Noto Sans</family></prefer></alias>\n\
             </fontconfig>\n",
            fonts_dir.display(),
            artifacts.join("fc-cache").display(),
        ),
    )
    .unwrap();

    const VF_PROBE_B_ONLY_EL: &str = r##";;; -*- lexical-binding: t -*-
(defun gh612-vf-font-at (pos)
  (let ((f (ignore-errors (font-at pos))))
    (if (fontp f)
        (format "%s:%s:%s"
                (or (font-get f :family) "unknown")
                (or (font-get f :weight) "unknown")
                (or (font-get f :slant) "unknown"))
      "nil")))

(defun gh612-vf-run ()
  (set-fontset-font nil (cons #x1D00 #x1D0F) (font-spec :registry "iso10646-1"))
  (let ((buf (get-buffer-create "*gh612-vf-b*"))
        (out (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (with-current-buffer buf
      (erase-buffer)
      (insert (propertize (concat "A\n" (string #x1D02) "\n") 'face 'bold-italic))
      (goto-char (point-min)))
    (switch-to-buffer buf)
    (redisplay t)
    (let ((samples (list (cons 1 (gh612-vf-font-at 1))
                         (cons 3 (gh612-vf-font-at 3)))))
      (with-temp-file out
        (dolist (entry samples)
          (insert (format "FONT-AT %d %s\n" (car entry) (cdr entry))))
        (insert "COMMIT-EDITING-PASS\n")))))

(run-with-timer
 0.2 nil
 (lambda ()
   (unwind-protect
       (condition-case err (gh612-vf-run)
         (error
          (with-temp-file (getenv "NEOMACS_COMMIT_RESULT_FILE")
            (insert (format "ERROR: %S\n" err)))))
     (kill-emacs 0))))
"##;

    const VF_PROBE_A_THEN_B_EL: &str = r##";;; -*- lexical-binding: t -*-
(defun gh612-vf-font-at (pos)
  (let ((f (ignore-errors (font-at pos))))
    (if (fontp f)
        (format "%s:%s:%s"
                (or (font-get f :family) "unknown")
                (or (font-get f :weight) "unknown")
                (or (font-get f :slant) "unknown"))
      "nil")))

(defun gh612-vf-run ()
  (set-fontset-font nil (cons #x1D00 #x1D0F) (font-spec :registry "iso10646-1"))
  (let ((buf (get-buffer-create "*gh612-vf-ab*"))
        (out (getenv "NEOMACS_COMMIT_RESULT_FILE")))
    (with-current-buffer buf
      (erase-buffer)
      ;; U+1D00 (A) is covered only by Noto Sans VF (X); U+1D02 (B) is covered
      ;; by both Noto Sans VF (X) and higher-scoring DejaVu Sans Mono Oblique
      ;; (Y). Opening X on A must cause B to reuse X.
      (insert (propertize
               (concat "A\n" (string #x1D00) "\n" (string #x1D02) "\n")
               'face 'bold-italic))
      (goto-char (point-min)))
    (switch-to-buffer buf)
    (redisplay t)
    (let ((samples (list (cons 1 (gh612-vf-font-at 1))
                         (cons 3 (gh612-vf-font-at 3))
                         (cons 5 (gh612-vf-font-at 5)))))
      (with-temp-file out
        (dolist (entry samples)
          (insert (format "FONT-AT %d %s\n" (car entry) (cdr entry))))
        (insert "COMMIT-EDITING-PASS\n")))))

(run-with-timer
 0.2 nil
 (lambda ()
   (unwind-protect
       (condition-case err (gh612-vf-run)
         (error
          (with-temp-file (getenv "NEOMACS_COMMIT_RESULT_FILE")
            (insert (format "ERROR: %S\n" err)))))
     (kill-emacs 0))))
"##;

    let run_probe = |label: &str, binary: &Path, script: &str| -> Vec<(usize, String)> {
        let dir = neomacs_test_env::TestScratchDir::new(&format!("gui-vf-probe-{label}"))
            .expect("create owned GUI scratch");
        fs::create_dir_all(&dir).unwrap();
        let script_path = dir.join("vf-probe.el");
        fs::write(&script_path, script).unwrap();
        let result_path = dir.join("probe-result.txt");
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&dir.join("session"))
            .unwrap();
        let mut plan = GuiTestPlan::new(
            GuiBackend::LinuxX11,
            &root,
            &dir,
            GuiScenario::new(label, &script_path),
        )
        .without_paint_proof()
        .with_program(binary.to_path_buf())
        .with_args([
            "-Q".to_string(),
            "-l".to_string(),
            script_path.display().to_string(),
        ])
        .with_env(
            "NEOMACS_COMMIT_RESULT_FILE",
            result_path.to_string_lossy().into_owned(),
        )
        .with_env("FONTCONFIG_FILE", fc_path.to_string_lossy().into_owned())
        .with_env("RUST_LOG", "warn")
        .with_env("GSETTINGS_BACKEND", "memory")
        .with_env("GDK_BACKEND", "x11");
        for (key, value) in session.env() {
            plan = plan.with_env(key, value);
        }
        let result = plan
            .run_with(
                &mut ProcessGuiCommandRunner,
                GuiRunOptions::with_timeout(Duration::from_secs(30)),
            )
            .unwrap();
        drop(session);
        let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
        let output = fs::read_to_string(&result_path).unwrap_or_default();
        let context = format!("{result:#?}\noutput:\n{output}\nstderr:\n{stderr}");
        assert!(!result.timed_out, "VF font-at probe timed out:\n{context}");
        assert_eq!(result.exit_code, Some(0), "{context}");
        assert!(output.contains("COMMIT-EDITING-PASS"), "{context}");
        output
            .lines()
            .filter_map(|line| line.strip_prefix("FONT-AT "))
            .map(|rest| {
                let mut parts = rest.splitn(2, ' ');
                let pos: usize = parts.next().unwrap().parse().unwrap();
                let font = parts.next().unwrap_or("").to_owned();
                (pos, font)
            })
            .collect()
    };

    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = neo_binary(&root);

    // 1. Control (`B-only`): prove Y (`DejaVu Sans Mono:regular:oblique`)
    //    strictly outscores VF X (`Noto Sans`) on fresh selection for U+1D02.
    let gnu_b_only = run_probe("gnu-b-only", &oracle.executable_path(), VF_PROBE_B_ONLY_EL);
    let neo_b_only = run_probe("neo-b-only", &neo, VF_PROBE_B_ONLY_EL);
    assert_eq!(gnu_b_only.len(), 2, "gnu B-only samples: {gnu_b_only:?}");
    assert!(
        gnu_b_only[1].1.starts_with("DejaVu Sans Mono:"),
        "expected Y (DejaVu Sans Mono Oblique) to win fresh selection for U+1D02 in GNU: {gnu_b_only:?}"
    );
    assert_eq!(
        neo_b_only, gnu_b_only,
        "fresh selection control (B-only) drifted from GNU 31.1: neo={neo_b_only:?} gnu={gnu_b_only:?}"
    );

    // 2. Reuse (`A-then-B`): opening VF X (`Noto Sans`) on U+1D00 must cause
    //    U+1D02 to reuse VF X in both GNU and Neomacs instead of picking Y.
    let gnu_ab = run_probe(
        "gnu-a-then-b",
        &oracle.executable_path(),
        VF_PROBE_A_THEN_B_EL,
    );
    let neo_ab = run_probe("neo-a-then-b", &neo, VF_PROBE_A_THEN_B_EL);
    assert_eq!(gnu_ab.len(), 3, "gnu A-then-B samples: {gnu_ab:?}");
    assert!(
        gnu_ab[1].1.starts_with("Noto Sans:") && gnu_ab[2].1 == gnu_ab[1].1,
        "expected GNU to open Noto Sans VF on U+1D00 and reuse it for U+1D02: {gnu_ab:?}"
    );
    assert_eq!(
        neo_ab, gnu_ab,
        "VF fallback reuse (A-then-B) drifted from GNU Emacs 31.1: neo={neo_ab:?} gnu={gnu_ab:?}"
    );
}
