//! HEIC image parity against GNU Emacs 31.1 (`macos-ns`), with real windows.
//!
//! GNU loads `heic` through `NSImage` (`src/image.c:7935`,
//! `src/nsimage.m:151-204`).
#![cfg(target_os = "macos")]

use image::RgbaImage;
use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan,
    ProcessGuiCommandRunner, TestScratchDir,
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

#[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
fn write_images() -> TestScratchDir {
    let images = TestScratchDir::new("macos-heic-files").expect("create owned scratch");
    for (name, bytes) in FIXTURES {
        fs::write(images.join(name), bytes).expect("write image");
    }
    images
}

#[test]
fn macos_heic_images_match_gnu() {
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs 31.1 oracle"
    );
    let images = write_images();
    let gnu = observe(&root, &images, "macos-heic-gnu", &oracle.executable_path());
    let neo = observe(
        &root,
        &images,
        "macos-heic-neo",
        &neomacs_test_env::neomacs_binary_path(&root),
    );
    assert_eq!(neo, gnu);
}

/// Left, top, right and bottom of the pixels near COLOR.
fn bounds(pixels: &RgbaImage, columns: std::ops::Range<u32>, color: [u8; 3]) -> [u32; 4] {
    let mut bounds = [u32::MAX, u32::MAX, 0, 0];
    for (x, y, pixel) in pixels.enumerate_pixels() {
        let near = (0..3).all(|channel| pixel[channel].abs_diff(color[channel]) <= 24);
        if columns.contains(&x) && near {
            bounds = [
                bounds[0].min(x),
                bounds[1].min(y),
                bounds[2].max(x + 1),
                bounds[3].max(y + 1),
            ];
        }
    }
    bounds
}

/// `opaque.heic` is a red square to the left of a blue one. The orientation
/// in `rotated.heic` puts its red square above the blue one.
#[test]
fn visited_heic_files_are_painted() {
    let root = neomacs_infra::workspace_root();
    let artifacts = TestScratchDir::new("macos-heic-visit").expect("create owned scratch");
    let images = write_images();
    let session = DisplayHarness::for_backend(GuiBackend::Macos)
        .start_session(&artifacts)
        .unwrap();
    let mut plan = GuiTestPlan::new(
        GuiBackend::Macos,
        &root,
        &artifacts,
        GuiScenario::new(
            "heic-visit",
            root.join("crates/neomacs-gui-tests/fixtures/heic-visit.el"),
        ),
    )
    .with_program(neomacs_test_env::neomacs_binary_path(&root))
    .with_env("NEOMACS_HEIC_DIR", images.to_string_lossy().into_owned())
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000");
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
    assert!(!result.timed_out, "{result:#?}");
    assert_eq!(result.exit_code, Some(0), "{result:#?}");
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(&result.artifacts.gui_state).unwrap()).unwrap();
    assert_eq!(
        state["modes"],
        serde_json::json!(["image-mode", "image-mode"])
    );

    let pixels = image::open(&result.artifacts.png).unwrap().to_rgba8();
    let middle = pixels.width() / 2;
    let squares = |columns: std::ops::Range<u32>| {
        let red = bounds(&pixels, columns.clone(), [255, 0, 0]);
        let blue = bounds(&pixels, columns, [0, 0, 255]);
        for [left, top, right, bottom] in [red, blue] {
            assert!(right > left && bottom > top, "a square is not painted");
            assert!(
                (right - left).abs_diff(bottom - top) <= 4,
                "not a square: {left},{top} to {right},{bottom}"
            );
        }
        (red, blue)
    };
    let (red, blue) = squares(0..middle);
    assert_eq!(red[1], blue[1], "opaque.heic: same row");
    assert!(red[2] <= blue[0] + 4, "opaque.heic: red is on the left");
    let (red, blue) = squares(middle..pixels.width());
    assert_eq!(red[0], blue[0], "rotated.heic: same column");
    assert!(red[3] <= blue[1] + 4, "rotated.heic: red is on top");
}
