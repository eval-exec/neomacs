//! `fontset-info` on a graphical frame, against GNU Emacs 31.1 (`macos-ns`).
//!
//! GNU `Ffontset_info` (`src/fontset.c`) answers with the font requests of a
//! fontset and the fonts opened for them. Packages read it to find the name of
//! the frame's font: `frame-cmds.el` does so to enlarge it, and
//! `describe-fontset` prints it.
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{fs, path::Path, time::Duration};

/// One line for each form: the form's index and its value.
const PROBE_EL: &str = r#";;; -*- lexical-binding: t; coding: utf-8 -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)

(defvar probe-forms
  '((new-fontset "-*-Menlo-regular-normal-normal-*-*-*-*-*-*-*-fontset-probe"
                 '((ascii . "Menlo")
                   (han . ("PingFang SC" . "iso10646-1"))
                   (nil . "Monaco")))
    ;; The table and the default fontset behind it.
    (let ((info (fontset-info "fontset-probe")))
      (list (char-table-subtype info)
            (char-table-p (char-table-extra-slot info 0))
            (char-table-subtype (char-table-extra-slot info 0))
            (char-table-range info nil)
            (mapcar (lambda (ch) (aref info ch)) (list ?a #x4e00 #x3b1))))
    (let ((info (fontset-info t)))
      (list (char-table-subtype info)
            (char-table-extra-slot info 0)
            (length (char-table-range info nil))))
    ;; The name keeps the size and the style as they were asked for.
    (progn
      (set-fontset-font "fontset-probe" #xe9
                        (font-spec :family "Courier" :size 14 :weight 'bold))
      (set-fontset-font "fontset-probe" #xe9 "Menlo-9" nil 'append)
      (set-fontset-font "fontset-probe" #xe9 nil nil 'append)
      (aref (fontset-info "fontset-probe") #xe9))
    ;; A font that a face opened is listed after its request.
    (let ((family "PingFang SC"))
      (set-face-attribute 'bold-italic nil :fontset "fontset-probe"
                          :weight 'normal :slant 'normal)
      (switch-to-buffer "probe")
      (insert (propertize (string #x4e00) 'face 'bold-italic))
      (redisplay t)
      (let ((entry (assoc "-*-PingFang SC-*-*-*-*-*-*-*-*-*-*-iso10646-1"
                          (aref (fontset-info "fontset-probe") #x4e00))))
        (mapcar (lambda (name)
                  (and (string-search family name) t))
                entry)))
    ;; A second definition keeps the fallback fonts, and rules may be written
    ;; in three ways.
    (progn
      (new-fontset "fontset-probe"
                   '((ascii "Menlo" "Courier")
                     (greek . "Monaco")
                     (kana ("PingFang SC" . "iso10646-1"))
                     (nil . "Geneva")))
      (let ((info (fontset-info "fontset-probe")))
        (list (char-table-range info nil)
              (mapcar (lambda (ch) (aref info ch))
                      (list ?a #x4e00 #x3b1 #x3042)))))
    (new-fontset "fontset-probe" 1)
    (new-fontset "fontset-probe" '(1))
    (new-fontset "fontset-probe" '((?a . "Menlo")))
    ;; `symbol' is a script and a charset.
    (progn
      (set-fontset-font "fontset-probe" 'symbol "Menlo")
      (let ((info (fontset-info "fontset-probe")))
        (mapcar (lambda (ch) (aref info ch))
                (list ?a #xa0 #xb5 #x192 #x3b1 #x2200))))
    (fontset-info "no-such-fontset")
    (fontset-info 5)
    (fontset-info nil 5)
    (fontset-info 5 6)
    (let ((name (query-fontset (frame-parameter nil 'font))))
      (and name (char-table-p (fontset-info name (selected-frame)))))))

(run-at-time
 0.3 nil
 (lambda ()
   (setq coding-system-for-write 'utf-8)
   (with-temp-file (getenv "NEOMACS_FONTSET_INFO_RESULT")
     (let ((index 0) (out (current-buffer)))
       (dolist (form probe-forms)
         (let ((value (condition-case err (eval form t)
                        (error (list 'signal err)))))
           (set-buffer out)
           (insert (format "%d %S\n" index value)))
         (setq index (1+ index)))
       ;; The whole default fontset, as `fontset.el' made it.
       (let ((table (fontset-info t)) (start 0) (ch 0) previous)
         (while (<= ch (max-char))
           (let ((value (aref table ch)))
             (unless (equal value previous)
               (insert (format "default %x-%x %S\n" start (1- ch) previous))
               (setq previous value start ch)))
           (setq ch (1+ ch)))
         (insert (format "default %x-%x %S\n" start (max-char) previous)))
       (insert "END\n")))
   (kill-emacs 0)))
"#;

fn observe(root: &Path, binary: &Path, name: &str) -> String {
    let dir = neomacs_gui_tests::TestScratchDir::new(name).expect("create owned scratch");
    let script = dir.join("probe.el");
    let result_path = dir.join("result.txt");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, PROBE_EL).expect("write the probe");
    let result = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        &dir,
        GuiScenario::new("macos-fontset-info", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_FONTSET_INFO_RESULT",
        result_path.to_string_lossy().into_owned(),
    )
    .run_with(
        &mut ProcessGuiCommandRunner,
        GuiRunOptions::with_timeout(Duration::from_secs(30)),
    )
    .unwrap();
    let raw = fs::read_to_string(&result_path).unwrap_or_default();
    assert!(raw.ends_with("END\n"), "{result:#?}\noutput:\n{raw}");
    raw
}

#[test]
fn macos_fontset_info_matches_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let gnu = observe(&root, &oracle.executable_path(), "macos-fontset-info-gnu");
    let neo = observe(
        &root,
        &neomacs_test_env::neomacs_binary_path(&root),
        "macos-fontset-info-neo",
    );
    assert!(
        gnu.lines().any(|line| line == "4 (t t)"),
        "GNU must have opened the font of the Chinese character:\n{gnu}"
    );
    // The default fontset has hundreds of ranges, so show the first difference.
    for (neo, gnu) in neo.lines().zip(gnu.lines()) {
        assert_eq!(neo, gnu);
    }
    assert_eq!(neo.lines().count(), gnu.lines().count());
}
