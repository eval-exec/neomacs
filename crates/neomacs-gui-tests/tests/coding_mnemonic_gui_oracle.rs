#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Full-range coding mnemonics through the real graphical mode-line formatter.
//!
//! GNU 31.1 a360712c9d: coding.c:11005-11011,11531-11538 retains the
//! character integer; xdisp.c:29301 emits CHAR_STRING into the percent field.
//! xdisp.c:28642-28660 then consumes a C string. NUL truncation, raw-byte
//! strings and surrogate characters are therefore observed, not reconstructed
//! from a Rust Unicode scalar. Batch GNU returns an empty format-mode-line
//! result (xdisp.c:29040), so both editors run on actual X11 GUI frames.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const PROBE: &str = r#";;; -*- lexical-binding: t -*-
(unless (display-graphic-p)
  (error "Coding mnemonic oracle requires a graphical frame"))
(let ((rows nil))
  (define-coding-system 'coding-mnemonic-gui-oracle ""
    :coding-type 'utf-8 :mnemonic ?U :eol-type 'unix)
  (dolist (operation '(define put put-string))
    (dolist (ch '(0 #x3fff80 #xd800 #xdfff #x3fffff))
      (if (eq operation 'define)
          (define-coding-system 'coding-mnemonic-gui-oracle ""
            :coding-type 'utf-8 :mnemonic ch :eol-type 'unix)
        (coding-system-put 'coding-mnemonic-gui-oracle :mnemonic
                           (if (eq operation 'put-string) (string ch) ch)))
      (with-temp-buffer
        (setq buffer-file-coding-system 'coding-mnemonic-gui-oracle)
        (push
         (list operation ch
               (coding-system-get 'coding-mnemonic-gui-oracle :mnemonic)
               (mapcar
                (lambda (face)
                  (let ((rendered (format-mode-line "%z" face nil (current-buffer))))
                    (list (multibyte-string-p rendered) (string-to-list rendered))))
                '(nil 0)))
         rows))))
  ;; Keep EOL selection fixed at unix. Observe the combined %Z byte field,
  ;; including classification before a NUL, rather than joining independently
  ;; converted mnemonic and EOL strings. GNU copies the EOL string's SDATA
  ;; verbatim (xdisp.c:29327-29349), then consumes the combined C string.
  (dolist
      (case
       (list
        (list 'surrogate-unibyte-c0c1 #xd800
              (unibyte-string #xc0 #x80 #xc1 #xbf))
        (list 'surrogate-internal-raw #xd800 (string #x3fff80 #x3fffff))
        (list 'raw-mnemonic-unicode-eol #x3fff80 (string #x03bb))
        (list 'nul-mnemonic-before-eol 0 (concat (string #x03bb) "-suffix"))
        (list 'embedded-nul-eol ?U
              (concat "before" (string 0) "after" (string #x03bb)))
        (list 'unicode-eol ?U (string #x03bb #x96ea))
        (list 'unicode-prefix-nul-raw-suffix ?U
              (unibyte-string #xce #xbb 0 #xc0 #x80))))
    (let ((label (nth 0 case))
          (ch (nth 1 case))
          (eol (nth 2 case)))
      (define-coding-system 'coding-mnemonic-eol-gui-oracle-unix ""
        :coding-type 'utf-8 :mnemonic ch :eol-type 'unix)
      (with-temp-buffer
        (setq buffer-file-coding-system 'coding-mnemonic-eol-gui-oracle-unix)
        (let ((eol-mnemonic-unix eol))
          (push
           (list 'eol-field label ch
                 (list (multibyte-string-p eol) (string-to-list eol))
                 (mapcar
                  (lambda (face)
                    (let ((rendered (format-mode-line "%Z" face nil (current-buffer))))
                      (list (multibyte-string-p rendered) (string-to-list rendered))))
                  '(nil 0)))
           rows)))))
  (with-temp-file (getenv "NEOMACS_CODING_MNEMONIC_RESULT")
    (prin1 (list 'coding-mnemonic-v1 (nreverse rows)) (current-buffer))
    (terpri (current-buffer))))
(kill-emacs 0)
"#;

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: &Path,
    editor: &str,
) -> String {
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).expect("create coding mnemonic artifacts");
    let fixture = artifacts.join("coding-mnemonic.el");
    fs::write(&fixture, PROBE).expect("write shared coding mnemonic probe");
    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&artifacts.join("session"))
        .expect("start coding mnemonic GUI display");
    let result_path = artifacts.join("records.txt");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &artifacts,
        GuiScenario::new("coding-mnemonic", &fixture),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        fixture.display().to_string(),
    ])
    .with_env(
        "NEOMACS_CODING_MNEMONIC_RESULT",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .expect("run coding mnemonic GUI oracle");
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let records = fs::read_to_string(&result_path).unwrap_or_default();
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "{editor}: {result:#?}\nrecords:\n{records}\nstderr:\n{stderr}"
    );
    assert!(
        records.starts_with("(coding-mnemonic-v1 ((define 0 ")
            && records.contains("(put-string 4194303 ")
            && records.contains("(eol-field unicode-prefix-nul-raw-suffix "),
        "{editor} did not complete the tagged numeric probe: {records:?}"
    );
    records
}

#[test]
fn coding_mnemonics_preserve_full_emacs_characters_like_gnu_on_x11() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let _artifacts = neomacs_test_env::TestScratchDir::new("gui-coding-mnemonic-gui-oracle")
        .expect("create owned GUI scratch");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let neo = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let run_scratch_1 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-coding_mnemonic_gui_oracle-{}", "gnu"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let gnu = observe(&root, &run_scratch_1, &oracle.executable_path(), "gnu");
    let run_scratch_2 =
        neomacs_test_env::TestScratchDir::new(&format!("gui-coding_mnemonic_gui_oracle-{}", "neo"))
            .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let actual = observe(&root, &run_scratch_2, &neo, "neo");
    assert_eq!(
        actual, gnu,
        "coding mnemonic public values, string types and formatted character codes differ from GNU 31.1"
    );
}
