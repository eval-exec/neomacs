//! HEIC image parity against GNU Emacs 31.1 (`macos-ns`), with real windows.
//!
//! GNU loads `heic` through `NSImage` (`src/image.c:7935`,
//! `src/nsimage.m:151-204`).
#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{fs, path::Path, time::Duration};

/// GNU's size for truncated `:data` is not compared: `ns_load_image` reports
/// an undecodable `NSImage` as loaded, with the size (0 . 0).
const PROBE_EL: &str = r##";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t initial-scratch-message nil)
(defvar heic-out nil)
(defmacro heic-step (tag &rest body)
  `(push (format "%s %S" ,tag (condition-case err (progn ,@body) (error err))) heic-out))
(defun heic-data (file)
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert-file-contents-literally file)
    (buffer-string)))
(defun heic-run ()
  (setq default-directory (file-name-as-directory (getenv "NEOMACS_HEIC_DIR")))
  (heic-step "types" (list image-types (image-type-available-p 'heic)
                           (image-type-from-file-name "x.heif")
                           (and (image-supported-file-p "x.heic") t)))
  (dolist (name '("opaque" "alpha" "dpi144" "rotated" "junk" "truncated" "missing"))
    (let ((file (expand-file-name (concat name ".heic"))))
      (heic-step name
        (let ((image (create-image file 'heic)))
          (list (image-size image t) (image-metadata image) (image-mask-p image)
                (image-size (create-image file 'heic nil :width 20) t)
                (image-size (create-image file 'heic nil :index 1) t))))))
  (dolist (name '("opaque" "alpha" "dpi144" "rotated"))
    (let ((data (heic-data (concat name ".heic"))))
      (heic-step (concat name "-data")
        (let ((image (create-image data nil t)))
          (list (image-property image :type) (image-size image t) (image-mask-p image))))))
  (heic-step "junk-data" (image-size (create-image "junk" 'heic t) t))
  (heic-step "messages"
    (with-current-buffer "*Messages*"
      (let (lines)
        (goto-char (point-min))
        (while (re-search-forward "^\\(Unable to load image .*?\\)\\( \\[[0-9]+ times\\]\\)?$" nil t)
          (push (match-string 1) lines))
        (delete-dups (nreverse lines)))))
  (with-temp-file (getenv "NEOMACS_HEIC_RESULT")
    (dolist (line (nreverse heic-out)) (insert line "\n"))
    (insert "HEIC-PASS\n"))
  (kill-emacs 0))
(run-at-time 1 nil #'heic-run)
"##;

const FIXTURES: [(&str, &[u8]); 6] = [
    (
        "opaque.heic",
        include_bytes!("../../neomacs-renderer-wgpu/tests/fixtures/heic/opaque.heic"),
    ),
    (
        "alpha.heic",
        include_bytes!("../../neomacs-renderer-wgpu/tests/fixtures/heic/alpha.heic"),
    ),
    (
        "dpi144.heic",
        include_bytes!("../../neomacs-renderer-wgpu/tests/fixtures/heic/dpi144.heic"),
    ),
    (
        "rotated.heic",
        include_bytes!("../../neomacs-renderer-wgpu/tests/fixtures/heic/rotated.heic"),
    ),
    (
        "truncated.heic",
        include_bytes!("../../neomacs-renderer-wgpu/tests/fixtures/heic/truncated.heic"),
    ),
    ("junk.heic", b"junk"),
];

#[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
fn observe(root: &Path, images: &Path, name: &str, binary: &Path) -> String {
    let artifacts = TestScratchDir::new(name).expect("create owned scratch");
    let script = artifacts.join("probe.el");
    let result_path = artifacts.join("result.txt");
    fs::write(&script, PROBE_EL).expect("write probe");
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        &artifacts,
        GuiScenario::new("macos-heic-images", &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_string(),
        "-l".to_string(),
        script.display().to_string(),
    ])
    .with_env("NEOMACS_HEIC_DIR", images.to_string_lossy().into_owned())
    .with_env(
        "NEOMACS_HEIC_RESULT",
        result_path.to_string_lossy().into_owned(),
    );
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(45)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let output = fs::read_to_string(&result_path).unwrap_or_default();
    let context = format!("{} output:\n{output}\nstderr:\n{stderr}", binary.display());
    assert!(!result.timed_out, "{context}");
    assert_eq!(result.exit_code, Some(0), "{context}");
    assert!(output.contains("HEIC-PASS"), "{context}");
    output
}

#[test]
#[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
fn macos_heic_images_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let images = TestScratchDir::new("macos-heic-files").expect("create owned scratch");
    for (name, bytes) in FIXTURES {
        fs::write(images.join(name), bytes).expect("write image");
    }
    let gnu = observe(&root, &images, "macos-heic-gnu", &oracle.executable_path());
    let neo = observe(
        &root,
        &images,
        "macos-heic-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}
