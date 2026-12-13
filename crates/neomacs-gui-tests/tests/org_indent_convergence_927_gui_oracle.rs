#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! #927: Derived `org-mode` buffer with `org-startup-indented t`,
//! `visual-line-mode`, `header-line-format`, and `org-modern`-style font-lock
//! `display` properties must converge without `LayoutConvergenceError` and
//! match attested GNU Emacs 31.1's settled visual rows and cursor placement.
//!
//! Root cause (fixed in `1f41b00ef8`, parent `85377d9e38`, after v0.0.21
//! `7b3fa9d698`; generalized to `with_string_text_props_mut` in `d18f43a58d`):
//! `org-indent-mode` assigns the canonical empty string `""` as `line-prefix`
//! on level-1 headings (`lisp/org/org-indent.el:132-135, 299-313`). Before
//! `1f41b00ef8`, native mode-line/header-line formatting called
//! `clear_string_intervals` on that shared interval-free canonical empty
//! string, unconditionally advancing `LispCollectionRevision` and invalidating
//! the body's `CursorSourceDependencies` on every retry until
//! `LayoutConvergenceError { retry_count: 12, max_retries: 12, last_request:
//! LogicalInputsChanged }` rejected every frame.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan,
    ProcessGuiCommandRunner,
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[test]
fn org_indent_visual_line_header_line_converges_and_matches_gnu_on_x11() {
    let mut case_scratch = Vec::new();
    assert_eq!(std::env::var("NEOVM_ORACLE_MODE").as_deref(), Ok("verify"));
    let gnu = fs::canonicalize(neomacs_test_oracle::gnu::gnu_oracle().executable_path())
        .expect("GNU executable");
    let neo = PathBuf::from(
        std::env::var_os("NEOMACS_GUI_TEST_BINARY").expect("set already-built Neo executable"),
    );
    assert!(neo.is_file(), "missing Neo executable: {neo:?}");
    let root = neomacs_infra::workspace_root();
    let runtime = std::env::var_os("NEOMACS_RUNTIME_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.clone());
    let artifacts =
        neomacs_test_env::TestScratchDir::new("gui-org-indent-convergence-927-gui-oracle")
            .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();

    let prefix = gnu.parent().unwrap().parent().unwrap();
    let check = Command::new("bash")
        .arg(root.join("scripts/ci/check-gnu-oracle.sh"))
        .arg(&gnu)
        .arg("31.1")
        .arg(prefix.join("share/gnu-emacs-oracle/build-manifest"))
        .arg("a360712c9d272d950d8d8255ef74570f7e90b7d9")
        .output()
        .expect("GNU attestation command");
    assert!(check.status.success(), "GNU attestation failed: {check:?}");
    let proof = String::from_utf8_lossy(&check.stdout);
    assert!(proof.contains("oracle profile: linux-gtk3"), "{proof}");

    let fonts = artifacts.join("fonts.conf");
    fs::create_dir_all(artifacts.join("fc-cache")).unwrap();
    fs::write(
        &fonts,
        format!(
            "<fontconfig><dir>{}</dir><cachedir>{}</cachedir></fontconfig>",
            neomacs_test_fonts::desktop_fonts().directory().display(),
            artifacts.join("fc-cache").display(),
        ),
    )
    .unwrap();

    let gnu_samples = run_editor(
        &root,
        &artifacts,
        &fonts,
        &runtime,
        "gnu",
        &gnu,
        GuiBackend::LinuxX11,
        &mut case_scratch,
    );
    let neo_samples = run_editor(
        &root,
        &artifacts,
        &fonts,
        &runtime,
        "neo",
        &neo,
        GuiBackend::LinuxX11,
        &mut case_scratch,
    );
    assert_eq!(
        gnu_samples, neo_samples,
        "org-indent + visual-line + header-line settled rows must match GNU Emacs 31.1"
    );
}

fn run_editor(
    root: &Path,
    _artifacts: &Path,
    fonts: &Path,
    runtime: &Path,
    editor: &str,
    binary: &Path,
    backend: GuiBackend,
    case_scratch: &mut Vec<neomacs_test_env::TestScratchDir>,
) -> Value {
    let owned = neomacs_test_env::TestScratchDir::new("gui-owned-run").unwrap();
    case_scratch.push(owned.clone());
    fs::create_dir_all(&owned).unwrap();
    let session = DisplayHarness::for_backend(backend)
        .start_session(&owned.join("display"))
        .expect("owned display prerequisite");
    let result_path = owned.join("observations.json");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &owned,
        GuiScenario::new(
            format!("{editor}-org-indent-927"),
            root.join("crates/neomacs-gui-tests/fixtures/org-indent-convergence-927.el"),
        ),
    )
    .with_program(binary)
    .with_env(
        "NEOMACS_ORG_INDENT_927_RESULT",
        result_path.to_string_lossy(),
    )
    .with_env("FONTCONFIG_FILE", fonts.to_string_lossy())
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("RUST_LOG", "warn");
    if editor == "neo" {
        plan = plan
            .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "10000")
            .with_env("NEOMACS_RUNTIME_ROOT", runtime.to_string_lossy())
            .with_env("NEOMACS_ORG_INDENT_927_AWAIT_READBACK", "1");
    } else {
        plan = plan.without_paint_proof();
    }
    for key in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "TMPDIR",
    ] {
        let directory = owned.join(
            ::neomacs_test_env::RelativeTestPath::new(key.to_ascii_lowercase())
                .expect("relative test fixture path"),
        );
        fs::create_dir_all(&directory).unwrap();
        plan = plan.with_env(key, directory.to_string_lossy());
    }
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    if backend == GuiBackend::LinuxX11 {
        plan = plan.with_env("GDK_BACKEND", "x11");
    }

    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .expect("owned editor process");
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "{editor}: {result:#?}"
    );
    assert_eq!(result.status, GuiRunStatus::Passed, "{editor}: {result:#?}");

    for path in [
        &result.artifacts.stdout,
        &result.artifacts.stderr,
        &result.artifacts.neomacs_log,
    ] {
        let log = fs::read_to_string(path).unwrap_or_default();
        for forbidden in [
            "rejecting frame",
            "layout failed to converge",
            "LogicalInputsChanged",
            "retry budget exhausted",
            "DuplicateWindow",
        ] {
            assert!(
                !log.contains(forbidden),
                "{editor}: unexpected {forbidden:?} in {}:\n{log}",
                path.display()
            );
        }
    }

    let receipt: Value =
        serde_json::from_slice(&fs::read(&result_path).expect("completed #927 fixture receipt"))
            .expect("valid JSON receipt");
    assert!(receipt["error"].is_null(), "{editor}: {receipt}");
    let samples = receipt["samples"]
        .as_array()
        .expect("samples array in #927 receipt");
    assert_eq!(samples.len(), 3, "{editor}: {receipt}");
    for sample in samples {
        assert_eq!(sample["org_indent_mode"], true, "{editor}: {sample}");
        assert_eq!(sample["visual_line_mode"], true, "{editor}: {sample}");
        assert_eq!(sample["header_line_present"], true, "{editor}: {sample}");
        assert_eq!(sample["line_prefix_at_1"], "", "{editor}: {sample}");
        assert_eq!(sample["cursor_present"], true, "{editor}: {sample}");
    }

    if editor == "neo" {
        let png = image::open(&result.artifacts.png)
            .expect("actual GUI paint PNG")
            .to_rgba8();
        assert!(png.width() > 200 && png.height() > 100);
        let first = *png.get_pixel(0, 0);
        assert!(
            png.pixels().any(|pixel| *pixel != first),
            "{editor}: blank paint readback"
        );
    }

    receipt["samples"].clone()
}
