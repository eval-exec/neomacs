//! #908: `--name` / `x-resource-name` drives Wayland `app_id` and X11 `WM_CLASS`.
//!
//! GNU contract (`a360712c9d`):
//! - `lisp/term/common-win.el:138-143` (`x-handle-name-switch`): `-name`/`--name`
//!   sets `x-resource-name` and pushes `(name . <value>)` to `initial-frame-alist`.
//! - `lisp/term/x-win.el:1232-1239`, `lisp/term/pgtk-win.el:77-85`: when unset,
//!   `x-resource-name` defaults to `invocation-name` with `[.*]` replaced by `-`.
//! - `src/xfns.c:7651-7656`, `src/xterm.c:30687-30719`: X11 validates
//!   `x-resource-name` via `validate_x_resource_name()` (`src/frame.c:6179-6242`)
//!   and passes `--name <resource_name>` to `gtk_init`, producing
//!   `WM_CLASS(STRING) = "<validated_resource_name>", "Emacs"` across all frames
//!   of the session (independent of per-frame `title` or subsequent frames' `name`).
//! - `src/pgtkfns.c:2145`, `src/pgtkterm.c:7115-7141`: PGTK passes
//!   `x-resource-name` directly to `gtk_init("--name", ...)` so Wayland
//!   `xdg_toplevel.app_id` reflects `--name` (including reverse-DNS dots).
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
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

fn run_probe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    backend: GuiBackend,
    session_env: &[(String, String)],
    binary: &Path,
    editor: &str,
    extra_args: &[&str],
    second_frame_name: Option<&str>,
) -> Vec<String> {
    let fixture = root.join("crates/neomacs-gui-tests/fixtures/window-identity-probe.el");
    let _ = fs::remove_dir_all(artifacts);
    fs::create_dir_all(artifacts).unwrap();
    let result_path = artifacts.join("records.txt");
    let mut args: Vec<String> = vec!["-Q".to_string()];
    args.extend(extra_args.iter().map(|s| (*s).to_string()));
    args.push("-l".to_string());
    args.push(fixture.display().to_string());

    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new("window-identity", &fixture),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args(args)
    .with_env(
        "NEOMACS_COMMIT_RESULT_FILE",
        result_path.to_string_lossy().into_owned(),
    )
    .with_env(
        "NEOMACS_WINDOW_IDENTITY_BACKEND",
        match backend {
            GuiBackend::LinuxWayland => "wayland",
            GuiBackend::LinuxX11 => "x11",
            _ => unreachable!(),
        },
    )
    .with_env("GSETTINGS_BACKEND", "memory");
    if let Some(name) = second_frame_name {
        plan = plan.with_env("NEOMACS_WINDOW_IDENTITY_SECOND_FRAME", name);
    }
    match backend {
        GuiBackend::LinuxWayland => {
            plan = plan.with_env("WINIT_UNIX_BACKEND", "wayland");
        }
        GuiBackend::LinuxX11 => {
            plan = plan
                .with_env("WINIT_UNIX_BACKEND", "x11")
                .with_env("GDK_BACKEND", "x11");
        }
        _ => unreachable!(),
    }
    for (key, value) in session_env {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let stderr = fs::read_to_string(&result.artifacts.stderr).unwrap_or_default();
    let records = fs::read_to_string(&result_path).unwrap_or_default();
    assert!(
        !result.timed_out && result.exit_code == Some(0),
        "{editor} ({extra_args:?}): {result:#?}\nrecords:\n{records}\nstderr:\n{stderr}"
    );
    records.lines().map(str::to_owned).collect()
}

#[test]
fn wayland_name_flag_sets_sway_app_id() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let neo = neo_binary(&root);
    let base = neomacs_test_env::TestScratchDir::new("gui-window-identity-gui-oracle")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&base).unwrap();
    let sway = neomacs_infra::display::start_sway(
        &base.join("sway"),
        "output * resolution 1000x700\nxwayland disable\ndefault_border none\n",
    )
    .expect("start private headless sway");

    // 1. Default (no --name): app_id stays "neomacs".
    let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-window_identity_gui_oracle-{}",
        "default"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_1.clone());
    let default_records = run_probe(
        &root,
        &run_scratch_1,
        GuiBackend::LinuxWayland,
        sway.env(),
        &neo,
        "neo-default",
        &[],
        None,
    );
    assert!(
        default_records.first().is_some_and(|line| line
            .starts_with(r#"IDENTITY-INITIAL "neomacs" "Emacs" "#)
            && line.contains(r#"(("neomacs" "#)),
        "default Wayland app_id must be neomacs: {default_records:#?}"
    );

    // 2. --name "scratch-emacs" + 2nd frame with different `name`: both windows keep app_id "scratch-emacs".
    let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-window_identity_gui_oracle-{}",
        "custom"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_2.clone());
    let custom_records = run_probe(
        &root,
        &run_scratch_2,
        GuiBackend::LinuxWayland,
        sway.env(),
        &neo,
        "neo-custom",
        &["--name", "scratch-emacs"],
        Some("second-title"),
    );
    assert_eq!(
        custom_records,
        vec![
            r#"IDENTITY-INITIAL "scratch-emacs" "Emacs" "scratch-emacs" (("scratch-emacs" "scratch-emacs"))"#.to_string(),
            r#"IDENTITY-MULTI (("scratch-emacs" "scratch-emacs") ("scratch-emacs" "second-title"))"#.to_string(),
        ],
        "--name must set Wayland app_id on initial and subsequent frames"
    );

    // 3. -name, --name=VALUE, and reverse-DNS dotted --name.
    // On Wayland/PGTK (GNU `src/pgtkfns.c:2145`), `x-open-connection` passes
    // `x-resource-name` directly so reverse-DNS dots survive into `app_id`,
    // while later `x-get-resource` calls normalize the Lisp variable
    // `x-resource-name` (`src/frame.c:6179-6242`).
    for (label, args, expected_res_name, expected_frame_name, expected_app_id) in [
        (
            "short",
            vec!["-name", "short-scratch"],
            "short-scratch",
            "short-scratch",
            "short-scratch",
        ),
        (
            "eq",
            vec!["--name=eq-scratch"],
            "eq-scratch",
            "eq-scratch",
            "eq-scratch",
        ),
        (
            "dotted",
            vec!["--name", "org.example.scratch"],
            "org_example_scratch",
            "org.example.scratch",
            "org.example.scratch",
        ),
    ] {
        let run_scratch_3 = neomacs_test_env::TestScratchDir::new(&format!(
            "gui-window_identity_gui_oracle-{}",
            label
        ))
        .expect("create owned GUI run scratch");
        run_scratch.push(run_scratch_3.clone());
        let recs = run_probe(
            &root,
            &run_scratch_3,
            GuiBackend::LinuxWayland,
            sway.env(),
            &neo,
            label,
            &args,
            None,
        );
        let expected = format!(
            r#"IDENTITY-INITIAL "{expected_res_name}" "Emacs" "{expected_frame_name}" (("{expected_app_id}" "{expected_frame_name}"))"#
        );
        assert_eq!(recs, vec![expected], "Wayland {label} case mismatch");
    }

    // 4. --title alone must not override Wayland app_id.
    let run_scratch_4 = neomacs_test_env::TestScratchDir::new(&format!(
        "gui-window_identity_gui_oracle-{}",
        "title-only"
    ))
    .expect("create owned GUI run scratch");
    run_scratch.push(run_scratch_4.clone());
    let title_records = run_probe(
        &root,
        &run_scratch_4,
        GuiBackend::LinuxWayland,
        sway.env(),
        &neo,
        "neo-title-only",
        &["--title", "only-title"],
        None,
    );
    assert!(
        title_records.first().is_some_and(|line| line
            .starts_with(r#"IDENTITY-INITIAL "neomacs" "Emacs" "#)
            && line.ends_with(r#"(("neomacs" "only-title"))"#)),
        "--title must not alter Wayland app_id: {title_records:#?}"
    );
}

#[test]
fn x11_name_flag_matches_gnu_oracle_wm_class() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned GUI oracle"
    );
    let gnu_bin = oracle.executable_path();
    let neo_bin = neo_binary(&root);
    let base = neomacs_test_env::TestScratchDir::new("gui-window-identity-gui-oracle")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&base).unwrap();

    // `gnu_oracle().executable_path()` is canonicalized (e.g. `.../emacs-31.1`),
    // so GTK3's `gtk_init` derives `WM_CLASS` `res_class` by capitalizing
    // `argv[0]` (`"Emacs-31.1"` instead of `"Emacs"`), and `x-win.el` defaults
    // `x-resource-name` from `invocation-name` with `[.*]` -> `-`.
    let gnu_argv0 = gnu_bin
        .file_name()
        .expect("the canonical oracle path names an executable")
        .to_string_lossy();
    let gnu_default_instance = gnu_argv0.replace(['.', '*'], "-");
    let mut gnu_gtk_class_chars = gnu_argv0.chars();
    let gnu_gtk_class = match gnu_gtk_class_chars.next() {
        Some(first) => format!(
            "{}{}",
            first.to_ascii_uppercase(),
            gnu_gtk_class_chars.as_str()
        ),
        None => "Emacs".to_string(),
    };

    // Cases where GNU and Neomacs must produce identical WM_CLASS instance,
    // x-resource-name, x-resource-class, frame-name, and WM_NAME across both
    // initial and subsequent frames.
    for (label, args, second_frame) in [
        (
            "custom-multi",
            vec!["--name", "scratch-emacs"],
            Some("third-named"),
        ),
        ("short", vec!["-name", "short-scratch"], None),
        ("eq", vec!["--name=eq-scratch"], None),
        ("sanitized", vec!["--name", "my.dot*name"], None),
    ] {
        let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&base.join(format!("{label}-gnu-x11")))
            .unwrap();
        let run_scratch_5 = neomacs_test_env::TestScratchDir::new(&format!(
            "gui-window_identity_gui_oracle-{}",
            format!("{label}-gnu")
        ))
        .expect("create owned GUI run scratch");
        run_scratch.push(run_scratch_5.clone());
        let gnu = run_probe(
            &root,
            &run_scratch_5,
            GuiBackend::LinuxX11,
            gnu_session.env(),
            &gnu_bin,
            "gnu",
            &args,
            second_frame,
        );
        let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&base.join(format!("{label}-neo-x11")))
            .unwrap();
        let run_scratch_6 = neomacs_test_env::TestScratchDir::new(&format!(
            "gui-window_identity_gui_oracle-{}",
            format!("{label}-neo")
        ))
        .expect("create owned GUI run scratch");
        run_scratch.push(run_scratch_6.clone());
        let neo = run_probe(
            &root,
            &run_scratch_6,
            GuiBackend::LinuxX11,
            neo_session.env(),
            &neo_bin,
            "neo",
            &args,
            second_frame,
        );
        let gnu_normalized: Vec<String> = gnu
            .iter()
            .map(|line| line.replace(&format!(r#" "{gnu_gtk_class}" "#), r#" "Emacs" "#))
            .collect();
        assert_eq!(
            neo, gnu_normalized,
            "X11 WM_CLASS / x-resource-name mismatch vs GNU 31.1 for {label} ({args:?})\nraw gnu: {gnu:#?}"
        );
    }

    // Default (no --name) and --title alone: each binary uses its own invocation-name
    // (`emacs`/`emacs-31-1` vs `neomacs`) and does not let `--title` override WM_CLASS.
    for (label, args) in [
        ("default", vec![]),
        ("title-only", vec!["--title", "only-title"]),
    ] {
        let gnu_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&base.join(format!("{label}-gnu-x11")))
            .unwrap();
        let run_scratch_7 = neomacs_test_env::TestScratchDir::new(&format!(
            "gui-window_identity_gui_oracle-{}",
            format!("{label}-gnu")
        ))
        .expect("create owned GUI run scratch");
        run_scratch.push(run_scratch_7.clone());
        let gnu = run_probe(
            &root,
            &run_scratch_7,
            GuiBackend::LinuxX11,
            gnu_session.env(),
            &gnu_bin,
            "gnu",
            &args,
            None,
        );
        let expected_gnu_wm_class = format!(r#"(("{gnu_default_instance}" "{gnu_gtk_class}" "#);
        assert!(
            gnu.first()
                .is_some_and(|line| line.starts_with("IDENTITY-INITIAL ")
                    && line.contains(&expected_gnu_wm_class)),
            "GNU {label} WM_CLASS should be ({gnu_default_instance}, {gnu_gtk_class}): {gnu:#?}"
        );

        let neo_session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(&base.join(format!("{label}-neo-x11")))
            .unwrap();
        let run_scratch_8 = neomacs_test_env::TestScratchDir::new(&format!(
            "gui-window_identity_gui_oracle-{}",
            format!("{label}-neo")
        ))
        .expect("create owned GUI run scratch");
        run_scratch.push(run_scratch_8.clone());
        let neo = run_probe(
            &root,
            &run_scratch_8,
            GuiBackend::LinuxX11,
            neo_session.env(),
            &neo_bin,
            "neo",
            &args,
            None,
        );
        assert!(
            neo.first().is_some_and(|line| line
                .starts_with(r#"IDENTITY-INITIAL "neomacs" "Emacs" "#)
                && line.contains(r#"(("neomacs" "Emacs" "#)),
            "Neomacs {label} WM_CLASS should be (neomacs, Emacs): {neo:#?}"
        );
    }
}
