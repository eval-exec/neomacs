#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(any(target_os = "linux", target_os = "macos"))]

//! Cross-platform `M-x view-hello-file` complex-script shaping, `:script`
//! filtering, and `FONT_EXTRA_INDEX` propagation parity against attested
//! GNU Emacs 31.1 (`linux-gtk3` on X11, `macos-ns` on AppKit/CoreText).

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
    TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)

(defun hello-oracle-probe-line (label)
  (save-excursion
    (goto-char (point-min))
    (if (re-search-forward (concat "^" (regexp-quote label) "[^\t]*\t\\(.*\\)$") nil t)
        (let* ((beg (match-beginning 1))
               (end (match-end 1))
               (p beg)
               (comps nil))
          (goto-char beg)
          (unless (and (pos-visible-in-window-p beg)
                       (pos-visible-in-window-p (max beg (1- end))))
            (recenter 2)
            (redisplay t))
          (while (< p end)
            (let ((c (find-composition p nil nil t)))
              (if c
                  (progn
                    (push (list (- (car c) beg) (- (cadr c) (car c))) comps)
                    (setq p (max (1+ p) (cadr c))))
                (setq p (1+ p)))))
          (let* ((f (font-at beg))
                 (fam (and f (symbol-name (font-get f :family)))))
            (list label fam (nreverse comps))))
      (error "Missing HELLO label: %s" label))))

(defun hello-oracle-run ()
  (condition-case err
      (let ((out nil))
        (view-hello-file)
        (redisplay t)
        (dolist (label '("Arabic" "Bengali" "Burmese" "Devanagari" "Gujarati"
                         "Gurmukhi" "Hebrew" "Kannada" "Khmer" "Lao" "Malayalam"
                         "Odia" "Sinhala" "Tamil" "Telugu" "Thai" "Tibetan"))
          (push (format "hello %S" (hello-oracle-probe-line label)) out))
        (let* ((base-e (or (find-font (font-spec :family "DejaVu Sans"))
                           (find-font (font-spec :family "Menlo"))
                           (find-font (font-spec :family "Helvetica"))
                           (car (list-fonts (font-spec :registry "iso10646-1")))))
               (default-fam (font-get base-e :family))
               (spec (font-spec :family default-fam :lang 'en :script 'latin :user-spec "u"))
               (_ (font-put spec 'spec-custom '(1 2)))
               (listed (car (list-fonts spec)))
               (found (find-font spec))
               (e-default-file (font-get listed :file))
               (e-default-full (font-get listed :full-name))
               (_ (font-put listed 'my-prop '(3 4)))
               (_ (font-put listed 'family 'custom-sym))
               (_ (font-put listed :file "custom-ent-file"))
               (_ (font-put listed :full-name "custom-ent-full"))
               (f14 (open-font listed 14))
               (g14 (list (font-get f14 :lang)
                          (font-get f14 :script)
                          (font-get f14 :user-spec)
                          (font-get f14 'spec-custom)
                          (font-get f14 'my-prop)
                          (font-get f14 'family)
                          (eq (font-get f14 :family) default-fam)
                          e-default-file
                          e-default-full
                          (font-get f14 :file)
                          (font-get f14 :full-name)))
               (_ (font-put f14 'my-prop 'mutated-on-obj))
               (e-after-obj (font-get listed 'my-prop))
               (_ (font-put listed 'my-prop 'updated-on-entity))
               (f14b (open-font listed 14))
               (f16 (open-font listed 16))
               (otf-e (car (list-fonts (font-spec :registry "iso10646-1" :otf '(dev2 nil (rphf))))))
               (otf-o (and otf-e (open-font otf-e 14)))
               (_ (unless (and otf-e otf-o)
                    (error "Expected a font matching :otf (dev2 nil (rphf))")))
               (otf-res (list (font-get otf-e :otf)
                              (font-get otf-o :otf))))
          (push (format "extra-find %S" (list (font-get found :lang)
                                              (font-get found :script)
                                              (font-get found :user-spec)
                                              (font-get found 'spec-custom)))
                out)
          (push (format "extra-open %S" (list g14
                                              e-after-obj
                                              (eq f14 f14b)
                                              (font-get f14b 'my-prop)
                                              (font-get f16 'my-prop)))
                out)
          (push (format "extra-otf %S" otf-res) out)
          (let ((script-representative-chars
                 (cons '(neo-empty-script . [])
                       (cons '(neo-missing-script . [#x10FFFF])
                             script-representative-chars))))
            (push (format "script-empty %S"
                          (list (list-fonts (font-spec :script 'neo-empty-script))
                                (find-font (font-spec :script 'neo-empty-script))
                                (list-fonts (font-spec :script 'neo-missing-script))
                                (find-font (font-spec :script 'neo-missing-script))))
                  out)))
        (with-temp-file (getenv "NEOMACS_HELLO_ORACLE_RESULT")
          (dolist (line (nreverse out)) (insert line "\n"))
          (insert "HELLO-ORACLE-PASS\n"))
        (kill-emacs 0))
    (error
     (with-temp-file (getenv "NEOMACS_HELLO_ORACLE_RESULT")
       (insert (format "ERROR: %S\n" err)))
     (kill-emacs 1))))

(run-at-time 0.3 nil #'hello-oracle-run)
"##;

fn observe(root: &Path, name: &str, binary: &Path) -> String {
    let artifacts = TestScratchDir::new(name).expect("create owned scratch");
    let script = artifacts.join("probe.el");
    let result_path = artifacts.join("result.txt");
    fs::write(&script, PROBE_EL).expect("write probe");

    #[cfg(target_os = "linux")]
    let backend = GuiBackend::LinuxX11;
    #[cfg(target_os = "macos")]
    let backend = GuiBackend::Macos;

    #[cfg(target_os = "linux")]
    let session = DisplayHarness::Xvfb
        .start_session(&artifacts)
        .expect("start Xvfb session");
    #[cfg(target_os = "macos")]
    let session = DisplayHarness::for_backend(backend)
        .start_session(&artifacts)
        .expect("start macOS display session");

    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("hello-complex-scripts", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env(
        "NEOMACS_HELLO_ORACLE_RESULT",
        result_path.to_string_lossy().into_owned(),
    );

    #[cfg(target_os = "linux")]
    {
        plan = plan
            .with_env("GDK_BACKEND", "x11")
            .with_env("WINIT_UNIX_BACKEND", "x11");
    }

    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }

    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(120)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{} output:\n{output}\nstderr:\n{stderr}", binary.display());
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("HELLO-ORACLE-PASS"), "{context}");
    output
}

#[test]
fn hello_complex_scripts_and_font_extra_propagation_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned GNU Emacs 31.1 oracle"
    );
    let gnu = observe(
        &root,
        "hello-complex-scripts-gnu",
        &oracle.executable_path(),
    );
    let neo = observe(
        &root,
        "hello-complex-scripts-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert!(
        gnu.contains("extra-otf ((dev2 nil (rphf)) (dev2 nil (rphf)))"),
        "expected GNU oracle to resolve a qualifying :otf font:\n{gnu}"
    );
    assert_eq!(neo, gnu);
}
