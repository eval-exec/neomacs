use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::Command;
use std::time::Duration;

use neomacs_gui_tests::{
    Capability, CapabilitySet, DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandOutput,
    GuiCommandRunner, GuiRunOptions, GuiRunStatus, GuiScenario, GuiTestPlan, RunnerKind,
};

#[test]
fn command_environment_lookup_prefers_case_over_default() {
    let command = neomacs_gui_tests::CommandSpec {
        program: PathBuf::from("unused-editor"),
        args: Vec::new(),
        env: vec![
            ("TMPDIR".to_string(), "/default-tmp".to_string()),
            ("LC_ALL".to_string(), "C".to_string()),
            ("TMPDIR".to_string(), "/case-tmp".to_string()),
        ],
    };
    assert_eq!(command.env_value("TMPDIR"), Some("/case-tmp"));
    assert_eq!(command.env_value("LC_ALL"), Some("C"));
}

#[test]
fn a_full_capability_set_names_every_capability() {
    let set = CapabilitySet::from_capabilities(&Capability::all());
    // Literal slugs, not `Capability::slug`: the names are the manifest/CI
    // contract, so a typo or a collision must fail here.
    assert_eq!(
        set.names(),
        vec![
            "display",
            "scenario-driver",
            "native-input",
            "screen-capture",
            "compositor-control",
            "gnu-oracle",
            "surface-present",
        ]
    );
}

#[test]
fn capability_requirements_are_deduplicated_in_declaration_order() {
    let contract_scratch = neomacs_test_env::TestScratchDir::new("gui-command-contract").unwrap();
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        "checkout",
        &contract_scratch,
        GuiScenario::new("dedupe", "fixture.el"),
    )
    .require(Capability::Display)
    .require(Capability::ScenarioDriver)
    .require(Capability::Display);
    assert_eq!(
        plan.required_capabilities(),
        &[Capability::Display, Capability::ScenarioDriver]
    );
}

#[test]
fn every_backend_has_the_scenario_tier() {
    for backend in [
        GuiBackend::LinuxX11,
        GuiBackend::LinuxWayland,
        GuiBackend::Macos,
        GuiBackend::Windows,
    ] {
        let capabilities = backend.capabilities();
        assert!(
            capabilities.contains(Capability::Display),
            "{backend:?} must provide a display"
        );
        assert!(
            capabilities.contains(Capability::ScenarioDriver),
            "{backend:?} must support fixture-driven scenarios"
        );
    }
}

#[test]
fn compositor_control_is_a_harness_owned_linux_capability() {
    assert!(
        GuiBackend::LinuxX11
            .capabilities()
            .contains(Capability::CompositorControl)
    );
    assert!(
        GuiBackend::LinuxWayland
            .capabilities()
            .contains(Capability::CompositorControl)
    );
    assert!(
        !GuiBackend::Macos
            .capabilities()
            .contains(Capability::CompositorControl),
        "macOS runs in the logged-in desktop session, not a harness-owned compositor"
    );
    assert!(
        !GuiBackend::Windows
            .capabilities()
            .contains(Capability::CompositorControl)
    );
}

#[test]
fn missing_capabilities_are_reported_in_requirement_order() {
    let required = [
        Capability::GnuOracle,
        Capability::Display,
        Capability::CompositorControl,
    ];
    assert_eq!(
        GuiBackend::Macos.capabilities().missing(&required),
        vec![Capability::GnuOracle, Capability::CompositorControl]
    );
}

#[test]
fn a_missing_required_capability_skips_the_launch_and_names_itself() {
    let workspace_root = workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    let scenario = "unsupported-capability";
    let artifacts = GuiArtifactSet::new(&artifact_root, GuiBackend::Macos, scenario);
    let _ = std::fs::remove_file(&artifacts.json);
    let _ = std::fs::remove_file(&artifacts.stderr);

    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        &workspace_root,
        &artifact_root,
        GuiScenario::new(scenario, "fixture.el"),
    )
    .require(Capability::CompositorControl);
    let mut runner = FakeRunner {
        output: GuiCommandOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "the runner must not be called\n".to_string(),
            stderr: String::new(),
        },
        create_png: true,
        gui_state: None,
        frame_snapshot: None,
    };

    // The fake runner would write this file if it were invoked; its absence
    // proves the capability check short-circuited before any launch.
    let _ = std::fs::remove_file(&artifacts.png);
    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(5)),
        )
        .expect("an unsupported host still writes plan artifacts");

    assert_eq!(result.status, GuiRunStatus::Unsupported);
    assert_eq!(
        result.png_bytes, None,
        "an unsupported host must not run the editor"
    );
    assert!(
        !artifacts.png.exists(),
        "the runner was invoked before the capability check"
    );
    assert!(
        result
            .failure_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("compositor-control")),
        "{result:#?}"
    );
    let manifest = std::fs::read_to_string(&artifacts.json).expect("manifest");
    assert!(
        manifest.contains(r##""status":"unsupported""##),
        "{manifest}"
    );
    assert!(
        manifest.contains(r##""missing":["compositor-control"]"##),
        "{manifest}"
    );
    let stderr = std::fs::read_to_string(&artifacts.stderr).expect("stderr reason");
    assert!(stderr.contains("compositor-control"), "{stderr}");
}

#[test]
fn all_supported_backends_have_explicit_runner_kind() {
    let cases = [
        (GuiBackend::LinuxX11, RunnerKind::Xvfb),
        (GuiBackend::LinuxWayland, RunnerKind::WestonHeadless),
        (GuiBackend::Macos, RunnerKind::CurrentDesktopSession),
        (GuiBackend::Windows, RunnerKind::CurrentDesktopSession),
    ];

    for (backend, runner) in cases {
        assert_eq!(backend.runner_kind(), runner);
    }
}

#[test]
fn artifact_paths_are_backend_and_scenario_qualified() {
    let artifacts = GuiArtifactSet::new(
        PathBuf::from("target/neomacs-gui-tests"),
        GuiBackend::LinuxWayland,
        "startup-smoke",
    );

    assert_eq!(
        artifacts.json,
        PathBuf::from("target/neomacs-gui-tests/linux-wayland/startup-smoke.json")
    );
    assert_eq!(
        artifacts.png,
        PathBuf::from("target/neomacs-gui-tests/linux-wayland/startup-smoke.png")
    );
    assert_eq!(
        artifacts.stderr,
        PathBuf::from("target/neomacs-gui-tests/linux-wayland/startup-smoke.stderr.log")
    );
    assert_eq!(
        artifacts.stdout,
        PathBuf::from("target/neomacs-gui-tests/linux-wayland/startup-smoke.stdout.log")
    );
    assert_eq!(
        artifacts.gui_state,
        PathBuf::from("target/neomacs-gui-tests/linux-wayland/startup-smoke.gui-state.json")
    );
    assert_eq!(
        artifacts.frame_snapshot_json,
        PathBuf::from("target/neomacs-gui-tests/linux-wayland/startup-smoke.frame-snapshot.json")
    );
    assert_eq!(
        artifacts.frame_snapshot_txt,
        PathBuf::from("target/neomacs-gui-tests/linux-wayland/startup-smoke.frame-snapshot.txt")
    );
}

#[test]
fn artifact_paths_include_font_oracle_artifacts() {
    let artifacts = GuiArtifactSet::new(
        PathBuf::from("target/neomacs-gui-tests"),
        GuiBackend::LinuxX11,
        "font-selection-noto-bold",
    );

    assert_eq!(
        artifacts.gnu_font_result,
        PathBuf::from("target/neomacs-gui-tests/linux-x11/font-selection-noto-bold.gnu-result.el")
    );
    assert_eq!(
        artifacts.neomacs_font_result,
        PathBuf::from(
            "target/neomacs-gui-tests/linux-x11/font-selection-noto-bold.neomacs-result.el"
        )
    );
    assert_eq!(
        artifacts.font_oracle_diff,
        PathBuf::from(
            "target/neomacs-gui-tests/linux-x11/font-selection-noto-bold.font-oracle.diff"
        )
    );
    assert_eq!(
        artifacts.neomacs_log,
        PathBuf::from("target/neomacs-gui-tests/linux-x11/font-selection-noto-bold.neomacs.log")
    );
}

#[test]
fn font_selection_fixture_uses_matrix_cases_with_labels_and_probe_text() {
    let fixture =
        workspace_root().join("crates/neomacs-gui-tests/fixtures/font-selection-noto-bold.el");
    let contents = std::fs::read_to_string(&fixture).expect("font selection fixture should exist");

    assert!(contents.contains("neomacs-font-selection-cases"));
    assert!(contents.contains("neomacs-font-selection-weight-candidates"));
    assert!(contents.contains("neomacs-font-selection-slant-candidates"));
    assert!(contents.contains("neomacs-font-selection-size-candidates"));
    assert!(contents.contains("neomacs-font-selection-label"));
    for weight in [
        "thin",
        "ultra-light",
        "light",
        "semi-light",
        "regular",
        "medium",
        "semi-bold",
        "bold",
        "extra-bold",
        "black",
        "ultra-heavy",
    ] {
        assert!(
            contents.contains(&format!(":weight {weight}")),
            "fixture should probe GNU semantic weight candidate {weight}"
        );
    }
    for slant in [
        "reverse-oblique",
        "reverse-italic",
        "normal",
        "italic",
        "oblique",
    ] {
        assert!(
            contents.contains(&format!(":slant {slant}")),
            "fixture should probe GNU semantic slant candidate {slant}"
        );
    }
    assert!(contents.contains("\"noto-sans-weight-%s-h150-s12\""));
    assert!(contents.contains("\"noto-sans-slant-%s-h150-s12\""));
    assert!(contents.contains("\"noto-sans-size-bold-normal-h%s-s%s\""));
    assert!(contents.contains("\"Noto Sans\""));
    assert!(contents.contains(":height 220"));
    assert!(contents.contains(":size 18"));
    assert!(contents.contains("neomacs-font-selection-text \"neomacs\""));
    assert!(contents.contains(":text neomacs-font-selection-text"));
    assert!(contents.contains(":label"));
    assert!(contents.contains("font-at"));
    assert!(contents.contains("font-info"));
    assert!(contents.contains("NEOMACS_GUI_FONT_SELECTION_RESULT"));
    assert!(
        !contents.contains(":weight semibold"),
        "fixture should skip weight aliases"
    );
    assert!(
        !contents.contains(":weight heavy"),
        "fixture should skip weight aliases"
    );
}

#[test]
fn linux_x11_plan_sets_backend_and_readback_environment() {
    let contract_scratch = neomacs_test_env::TestScratchDir::new("gui-command-contract").unwrap();
    let scenario = GuiScenario::new("startup-smoke", "test/neomacs/neomacs-face-test.el");
    let plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        PathBuf::from("/repo"),
        &contract_scratch,
        scenario,
    );
    let command = plan.command_spec();

    assert_eq!(
        command.program,
        PathBuf::from("/repo/target/release-fast/neomacs")
    );
    assert!(command.args.contains(&"-Q".into()));
    assert!(command.args.contains(&"-l".into()));
    assert!(
        command
            .args
            .contains(&"test/neomacs/neomacs-face-test.el".into())
    );
    assert_eq!(command.env_value("WINIT_UNIX_BACKEND"), Some("x11"));
    assert_eq!(
        command.env_value("NEOMACS_DEBUG_FIRST_FRAME_READBACK"),
        Some("1")
    );
    assert_eq!(
        command.env_value("NEOMACS_DEBUG_SURFACE_READBACK"),
        Some("1")
    );
    assert_eq!(
        command.env_value("NEOMACS_DEBUG_SURFACE_READBACK_PNG"),
        Some(
            contract_scratch
                .join("linux-x11/startup-smoke.png")
                .to_str()
                .unwrap()
        )
    );
    assert_eq!(
        command.env_value("NEOMACS_GUI_FRAME_SNAPSHOT_JSON"),
        Some(
            contract_scratch
                .join("linux-x11/startup-smoke.frame-snapshot.json")
                .to_str()
                .unwrap()
        )
    );
    assert_eq!(
        command.env_value("NEOMACS_GUI_FRAME_SNAPSHOT_TXT"),
        Some(
            contract_scratch
                .join("linux-x11/startup-smoke.frame-snapshot.txt")
                .to_str()
                .unwrap()
        )
    );
    assert_eq!(
        command.env_value("NEOMACS_GUI_FONT_SELECTION_RESULT"),
        Some(
            contract_scratch
                .join("linux-x11/startup-smoke.neomacs-result.el")
                .to_str()
                .unwrap()
        )
    );
}

#[test]
fn display_harness_reports_missing_linux_display_inputs() {
    let x11 = DisplayHarness::for_backend(GuiBackend::LinuxX11);
    let wayland = DisplayHarness::for_backend(GuiBackend::LinuxWayland);

    assert_eq!(x11.required_env(), &["DISPLAY"]);
    assert_eq!(
        wayland.required_env(),
        &["XDG_RUNTIME_DIR", "WAYLAND_DISPLAY"]
    );
}

#[test]
fn svg_package_defaults_are_checkout_relative_and_preserve_explicit_overrides() {
    let contract_scratch = neomacs_test_env::TestScratchDir::new("gui-command-contract").unwrap();
    let plan = GuiTestPlan::new(
        GuiBackend::LinuxWayland,
        "checkout",
        &contract_scratch,
        GuiScenario::new("svg", "fixture.el"),
    )
    .with_env("NEOMACS_GUI_SVG_LIB_DIR", "custom-svg-lib")
    .with_svg_packages();
    let command = plan.command_spec();
    assert_eq!(
        command.env_value("NEOMACS_GUI_SVG_LIB_DIR"),
        Some("custom-svg-lib")
    );
    let expected = PathBuf::from("checkout").join("target/neomacs-gui-tests/packages/svg-tag-mode");
    assert_eq!(
        command.env_value("NEOMACS_GUI_SVG_TAG_MODE_DIR"),
        expected.to_str()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn wayland_session_owns_runtime_below_long_artifact_root() {
    let parent = neomacs_test_env::TestScratchDir::new("gui-long-contract")
        .expect("create owned GUI scratch parent");
    let long_base = parent.join(
        ::neomacs_test_env::RelativeTestPath::new(format!(
            "long-wayland-{}-{}",
            std::process::id(),
            "x".repeat(100)
        ))
        .expect("relative long artifact component"),
    );
    let root = neomacs_test_env::TestScratchDir::new_in(&long_base, "gui-session")
        .expect("create owned long GUI scratch");
    assert!(
        root.as_os_str().len() > 108,
        "fixture must exceed the Linux Unix-domain socket path limit"
    );
    let session = DisplayHarness::for_backend(GuiBackend::LinuxWayland)
        .start_session(&root)
        .expect("owned Wayland session tolerates a long checkout path");
    let get = |key: &str| {
        session
            .env()
            .iter()
            .find(|(name, _)| name == key)
            .unwrap()
            .1
            .clone()
    };
    let runtime = PathBuf::from(get("XDG_RUNTIME_DIR"));
    let owned_runtime = runtime.canonicalize().unwrap();
    assert!(owned_runtime.starts_with(root.canonicalize().unwrap()));
    assert!(runtime.join(get("WAYLAND_DISPLAY")).exists());
    drop(session);
    assert!(
        !owned_runtime.exists(),
        "session must remove its owned runtime directory"
    );
}

#[cfg(target_os = "linux")]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn x11_session_owns_authenticated_tcp_display_below_artifact_root() {
    let _workspace = neomacs_infra::workspace_root();
    let root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    assert_eq!(
        std::fs::read_dir(root.path()).unwrap().count(),
        0,
        "owned contract root starts empty"
    );

    let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&root)
        .expect("start authenticated TCP-only Xvfb");
    let display = session
        .env()
        .iter()
        .find_map(|(name, value)| (name == "DISPLAY").then_some(value.clone()))
        .expect("session publishes DISPLAY");
    let authority = session
        .env()
        .iter()
        .find_map(|(name, value)| (name == "XAUTHORITY").then_some(PathBuf::from(value)))
        .expect("session publishes XAUTHORITY");
    assert!(display.starts_with("127.0.0.1:"), "DISPLAY was {display}");
    assert!(authority.starts_with(&root));
    assert!(authority.is_file());
    for name in ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"] {
        assert_eq!(
            session
                .env()
                .iter()
                .find_map(|(key, value)| (key == name).then_some(value.as_str())),
            Some(""),
            "Xvfb clients must not inherit the user's Wayland connection"
        );
    }
    assert_eq!(
        session
            .env()
            .iter()
            .find_map(|(key, value)| (key == "GDK_BACKEND").then_some(value.as_str())),
        Some("x11"),
        "GTK clients must use the owned X11 display"
    );
    let owned_session_root = authority
        .parent()
        .expect("Xauthority is below an owned session root")
        .to_path_buf();

    let authenticated = Command::new("xdpyinfo")
        .env("DISPLAY", &display)
        .env("XAUTHORITY", &authority)
        .output()
        .expect("launch authenticated X11 client");
    assert!(
        authenticated.status.success(),
        "authenticated X11 client failed: {}",
        String::from_utf8_lossy(&authenticated.stderr)
    );

    let unauthorized_authority = owned_session_root.join("unauthorized-Xauthority");
    std::fs::write(&unauthorized_authority, []).expect("create empty unauthorized authority");
    let unauthorized = Command::new("xdpyinfo")
        .env("DISPLAY", &display)
        .env("XAUTHORITY", &unauthorized_authority)
        .output()
        .expect("launch unauthorized X11 client");
    assert!(
        !unauthorized.status.success(),
        "X11 server accepted a client without its generated cookie"
    );

    // The session, not the count of connected probe clients, owns server
    // lifetime. A reset between xdotool polls can race the editor's connection.
    let set_property = Command::new("xprop")
        .args([
            "-root",
            "-f",
            "NEOMACS_GUI_SESSION",
            "8s",
            "-set",
            "NEOMACS_GUI_SESSION",
            "alive",
        ])
        .env("DISPLAY", &display)
        .env("XAUTHORITY", &authority)
        .output()
        .expect("set owned X11 session marker");
    assert!(set_property.status.success(), "{set_property:?}");
    let read_property = Command::new("xprop")
        .args(["-root", "NEOMACS_GUI_SESSION"])
        .env("DISPLAY", &display)
        .env("XAUTHORITY", &authority)
        .output()
        .expect("read marker after the previous client disconnected");
    assert!(
        read_property.status.success()
            && String::from_utf8_lossy(&read_property.stdout).contains("alive"),
        "X11 session reset between clients: {read_property:?}"
    );

    // A second session starts with the same display-number candidate. It
    // must not accept the first server's TCP listener as its own readiness.
    let second_root = root.join("second-session");
    let second = DisplayHarness::for_backend(GuiBackend::LinuxX11)
        .start_session(&second_root)
        .expect("start an independently authenticated second X11 session");
    let second_display = second
        .env()
        .iter()
        .find_map(|(name, value)| (name == "DISPLAY").then_some(value))
        .unwrap();
    assert_ne!(second_display, &display, "sessions must not share a server");
    let second_client = Command::new("xdpyinfo")
        .envs(second.env().iter().map(|(name, value)| (name, value)))
        .output()
        .expect("connect using the second session's own credentials");
    assert!(second_client.status.success(), "{second_client:?}");
    drop(second);
    std::fs::remove_dir(&second_root).expect("remove empty second session root");

    drop(session);
    assert!(!owned_session_root.exists());
    std::fs::remove_dir(&root).expect("remove exact empty contract root");
}

#[test]
fn test_plan_injects_display_session_environment() {
    let contract_scratch = neomacs_test_env::TestScratchDir::new("gui-command-contract").unwrap();
    let scenario = GuiScenario::new("startup-smoke", "test/neomacs/neomacs-face-test.el");
    let plan = GuiTestPlan::new(
        GuiBackend::LinuxWayland,
        PathBuf::from("/repo"),
        &contract_scratch,
        scenario,
    )
    .with_env("XDG_RUNTIME_DIR", "/fixture/neomacs-wayland")
    .with_env("WAYLAND_DISPLAY", "neomacs-gui-tests");
    let command = plan.command_spec();

    assert_eq!(command.env_value("WINIT_UNIX_BACKEND"), Some("wayland"));
    assert_eq!(
        command.env_value("XDG_RUNTIME_DIR"),
        Some("/fixture/neomacs-wayland")
    );
    assert_eq!(
        command.env_value("WAYLAND_DISPLAY"),
        Some("neomacs-gui-tests")
    );
}

#[test]
fn test_plan_can_override_neomacs_binary_path() {
    let contract_scratch = neomacs_test_env::TestScratchDir::new("gui-command-contract").unwrap();
    let scenario = GuiScenario::new("startup-smoke", "test/neomacs/neomacs-face-test.el");
    let plan = GuiTestPlan::new(
        GuiBackend::LinuxWayland,
        PathBuf::from("/repo"),
        &contract_scratch,
        scenario,
    )
    .with_program("/repo/target/release/neomacs");

    assert_eq!(
        plan.command_spec().program,
        PathBuf::from("/repo/target/release/neomacs")
    );
}

#[test]
fn test_plan_can_drive_an_init_directory_startup_surface() {
    let contract_scratch = neomacs_test_env::TestScratchDir::new("gui-command-contract").unwrap();
    let scenario = GuiScenario::new("startup-lifecycle", "/repo/fixtures/init/init.el");
    let plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        PathBuf::from("/repo"),
        &contract_scratch,
        scenario,
    )
    .with_args(["--init-directory", "/repo/fixtures/init"]);

    assert_eq!(
        plan.command_spec().args,
        vec!["--init-directory", "/repo/fixtures/init"]
    );
}

#[test]
fn test_plan_materializes_json_manifest_artifact() {
    let workspace_root = neomacs_infra::workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    let artifacts = GuiArtifactSet::new(&artifact_root, GuiBackend::LinuxWayland, "startup-smoke");
    let _ = std::fs::remove_file(&artifacts.json);

    let scenario = GuiScenario::new("startup-smoke", "test/neomacs/neomacs-face-test.el");
    let plan = GuiTestPlan::new(
        GuiBackend::LinuxWayland,
        &workspace_root,
        &artifact_root,
        scenario,
    );

    let written = plan.write_manifest().expect("manifest should be written");
    let manifest = std::fs::read_to_string(&written.json).expect("manifest should be readable");

    assert_eq!(written.json, artifacts.json);
    assert!(!written.png.exists());
    assert!(manifest.contains(r##""status":"planned""##));
    assert!(manifest.contains(r##""backend":"linux-wayland""##));
    assert!(manifest.contains(r##""runner":"weston-headless""##));
    assert!(manifest.contains(&format!(
        r##""program":"{}""##,
        workspace_root.join("target/release-fast/neomacs").display()
    )));
    assert!(manifest.contains(r##""expected_artifacts":"##));
    assert!(manifest.contains(&format!(r##""png":"{}""##, artifacts.png.display())));
}

#[test]
fn run_with_runner_writes_ai_readable_result_artifacts() {
    let workspace_root = workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    let artifacts = GuiArtifactSet::new(&artifact_root, GuiBackend::LinuxWayland, "runner-success");
    let _ = std::fs::remove_file(&artifacts.json);
    let _ = std::fs::remove_file(&artifacts.png);
    let _ = std::fs::remove_file(&artifacts.stderr);
    let _ = std::fs::remove_file(&artifacts.stdout);

    let plan = GuiTestPlan::new(
        GuiBackend::LinuxWayland,
        &workspace_root,
        &artifact_root,
        GuiScenario::new("runner-success", "test/neomacs/neomacs-face-test.el"),
    );
    let mut runner = FakeRunner {
        output: GuiCommandOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: "ready\n".to_string(),
            stderr: "Debug surface readback: bottom_band_avg=(1.0, 2.0, 3.0, 4.0)\n".to_string(),
        },
        create_png: true,
        gui_state: None,
        frame_snapshot: None,
    };

    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(5)),
        )
        .expect("runner result should be written");
    let manifest = std::fs::read_to_string(&artifacts.json).expect("result json should exist");
    let stderr = std::fs::read_to_string(&artifacts.stderr).expect("stderr log should exist");
    let stdout = std::fs::read_to_string(&artifacts.stdout).expect("stdout log should exist");

    assert_eq!(result.status, GuiRunStatus::Passed);
    assert_eq!(result.png_bytes, Some(7));
    assert_eq!(result.stderr_bytes, stderr.len() as u64);
    assert_eq!(result.stdout_bytes, stdout.len() as u64);
    assert!(manifest.contains(r##""status":"passed""##));
    assert!(manifest.contains(r##""png_exists":true"##));
    assert!(manifest.contains(r##""readback_diagnostics":["Debug surface readback:"##));
    assert!(stderr.contains("bottom_band_avg"));
}

#[test]
fn run_with_runner_reports_missing_png_as_failed_text_result() {
    let workspace_root = workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    let artifacts = GuiArtifactSet::new(&artifact_root, GuiBackend::LinuxWayland, "runner-no-png");
    let _ = std::fs::remove_file(&artifacts.json);
    let _ = std::fs::remove_file(&artifacts.png);
    let _ = std::fs::remove_file(&artifacts.stderr);

    let plan = GuiTestPlan::new(
        GuiBackend::LinuxWayland,
        &workspace_root,
        &artifact_root,
        GuiScenario::new("runner-no-png", "test/neomacs/neomacs-face-test.el"),
    )
    .require(Capability::SurfacePresent);
    let mut runner = FakeRunner {
        output: GuiCommandOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: String::new(),
            stderr: "renderer exited without readback\n".to_string(),
        },
        create_png: false,
        gui_state: None,
        frame_snapshot: None,
    };

    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(5)),
        )
        .expect("runner result should be written");
    let manifest = std::fs::read_to_string(&artifacts.json).expect("result json should exist");

    assert_eq!(result.status, GuiRunStatus::Failed);
    assert_eq!(result.png_bytes, None);
    assert!(manifest.contains(r##""status":"failed""##));
    assert!(manifest.contains(r##""png_exists":false"##));
    assert!(manifest.contains("PNG artifact was not generated"));
}

#[test]
fn a_semantic_plan_succeeds_without_a_paint_readback() {
    let workspace_root = workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    let scenario = "semantic-no-png";
    let artifacts = GuiArtifactSet::new(&artifact_root, GuiBackend::Macos, scenario);
    let _ = std::fs::remove_file(&artifacts.json);
    let _ = std::fs::remove_file(&artifacts.png);
    let _ = std::fs::remove_file(&artifacts.stderr);

    // Semantic scenarios opt out of the paint proof explicitly; the default
    // for a plan that never opts out is still "the PNG must exist".
    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        &workspace_root,
        &artifact_root,
        GuiScenario::new(scenario, "fixture.el"),
    )
    .without_paint_proof();
    let mut runner = FakeRunner {
        output: GuiCommandOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: String::new(),
            stderr: String::new(),
        },
        create_png: false,
        gui_state: None,
        frame_snapshot: Some((
            r#"{"frames":[{"frame_id":1}]}"#.to_string(),
            "=== frame 1 ===\n".to_string(),
        )),
    };

    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(5)),
        )
        .expect("a semantic run writes its artifacts");

    assert_eq!(result.status, GuiRunStatus::Passed, "{result:#?}");
    assert_eq!(result.png_bytes, None);
    assert!(result.frame_snapshot_json_bytes.is_some());
    assert!(result.failure_reason.is_none());
}

#[test]
fn a_plan_without_an_opt_out_still_requires_a_paint_readback() {
    let workspace_root = workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    let scenario = "paint-default";
    let artifacts = GuiArtifactSet::new(&artifact_root, GuiBackend::Macos, scenario);
    let _ = std::fs::remove_file(&artifacts.json);
    let _ = std::fs::remove_file(&artifacts.png);
    let _ = std::fs::remove_file(&artifacts.stderr);

    let plan = GuiTestPlan::new(
        GuiBackend::Macos,
        &workspace_root,
        &artifact_root,
        GuiScenario::new(scenario, "fixture.el"),
    );
    let mut runner = FakeRunner {
        output: GuiCommandOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: String::new(),
            stderr: String::new(),
        },
        create_png: false,
        gui_state: None,
        frame_snapshot: Some((
            r#"{"frames":[{"frame_id":1}]}"#.to_string(),
            "=== frame 1 ===\n".to_string(),
        )),
    };

    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(5)),
        )
        .expect("the run records its status even when the paint proof is absent");

    assert_eq!(result.status, GuiRunStatus::Failed, "{result:#?}");
    assert_eq!(
        result.failure_reason.as_deref(),
        Some("PNG artifact was not generated")
    );
}

#[test]
fn run_with_runner_treats_timeout_after_png_as_successful_capture() {
    let workspace_root = workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    let artifacts = GuiArtifactSet::new(
        &artifact_root,
        GuiBackend::LinuxWayland,
        "runner-timeout-png",
    );
    let _ = std::fs::remove_file(&artifacts.json);
    let _ = std::fs::remove_file(&artifacts.png);
    let _ = std::fs::remove_file(&artifacts.stderr);

    let plan = GuiTestPlan::new(
        GuiBackend::LinuxWayland,
        &workspace_root,
        &artifact_root,
        GuiScenario::new("runner-timeout-png", "test/neomacs/neomacs-face-test.el"),
    )
    .require(Capability::SurfacePresent);
    let mut runner = FakeRunner {
        output: GuiCommandOutput {
            exit_code: None,
            timed_out: true,
            stdout: String::new(),
            stderr: "First-frame surface readback: ok\n".to_string(),
        },
        create_png: true,
        gui_state: None,
        frame_snapshot: None,
    };

    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(5)),
        )
        .expect("runner result should be written");
    let manifest = std::fs::read_to_string(&artifacts.json).expect("result json should exist");

    assert_eq!(result.status, GuiRunStatus::Passed);
    assert!(result.timed_out);
    assert!(manifest.contains(r##""status":"passed""##));
    assert!(manifest.contains(r##""timed_out":true"##));
}

#[test]
fn run_with_runner_includes_fixture_visible_text_snapshot() {
    let workspace_root = workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    let artifacts =
        GuiArtifactSet::new(&artifact_root, GuiBackend::LinuxWayland, "runner-gui-state");
    let _ = std::fs::remove_file(&artifacts.json);
    let _ = std::fs::remove_file(&artifacts.png);
    let _ = std::fs::remove_file(&artifacts.stderr);
    let _ = std::fs::remove_file(&artifacts.gui_state);

    let plan = GuiTestPlan::new(
        GuiBackend::LinuxWayland,
        &workspace_root,
        &artifact_root,
        GuiScenario::new("runner-gui-state", "test/neomacs/neomacs-face-test.el"),
    );
    let mut runner = FakeRunner {
        output: GuiCommandOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: String::new(),
            stderr: "First-frame surface readback: ok\n".to_string(),
        },
        create_png: true,
        gui_state: Some(r##"{"buffer_name":"*neomacs-gui-smoke*","visible_text":"NeoMacs GUI smoke line 00\nNeoMacs GUI smoke line 01\n"}"##.to_string()),
        frame_snapshot: None,
    };

    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(5)),
        )
        .expect("runner result should be written");
    let manifest = std::fs::read_to_string(&artifacts.json).expect("result json should exist");

    assert!(result.gui_state_bytes.unwrap_or_default() > 0);
    assert!(manifest.contains(r##""gui_state":"##));
    assert!(manifest.contains(r##""buffer_name":"*neomacs-gui-smoke*""##));
    assert!(manifest.contains("NeoMacs GUI smoke line 00"));
}

#[test]
fn run_with_runner_records_frame_snapshot_artifacts() {
    let workspace_root = workspace_root();
    let artifact_root = neomacs_test_env::TestScratchDir::new("gui-harness-contract")
        .expect("create owned GUI scratch");
    let artifacts = GuiArtifactSet::new(&artifact_root, GuiBackend::LinuxWayland, "runner-snap");
    let _ = std::fs::remove_file(&artifacts.json);
    let _ = std::fs::remove_file(&artifacts.png);
    let _ = std::fs::remove_file(&artifacts.stderr);
    let _ = std::fs::remove_file(&artifacts.frame_snapshot_json);
    let _ = std::fs::remove_file(&artifacts.frame_snapshot_txt);

    let plan = GuiTestPlan::new(
        GuiBackend::LinuxWayland,
        &workspace_root,
        &artifact_root,
        GuiScenario::new("runner-snap", "test/neomacs/neomacs-face-test.el"),
    );
    let mut runner = FakeRunner {
        output: GuiCommandOutput {
            exit_code: Some(0),
            timed_out: false,
            stdout: String::new(),
            stderr: "First-frame surface readback: ok\n".to_string(),
        },
        create_png: true,
        gui_state: None,
        frame_snapshot: Some((
            r##"{"frames":[{"frame_id":1}]}"##.to_string(),
            "=== frame 1: 80x24 cols 640x384 px ===\n".to_string(),
        )),
    };

    let result = plan
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(5)),
        )
        .expect("runner result should be written");
    let manifest = std::fs::read_to_string(&artifacts.json).expect("result json should exist");

    assert!(result.frame_snapshot_json_bytes.unwrap_or_default() > 0);
    assert!(result.frame_snapshot_txt_bytes.unwrap_or_default() > 0);
    assert!(manifest.contains(r##""frame_snapshot_json_exists":true"##));
    assert!(manifest.contains(r##""frame_snapshot_txt_exists":true"##));
}

fn workspace_root() -> PathBuf {
    neomacs_infra::workspace_root()
}

#[test]
fn run_result_keeps_scratch_until_caller_drops_it() {
    fn run_with_local_scratch() -> neomacs_gui_tests::GuiRunResult {
        let scratch = neomacs_test_env::TestScratchDir::new("gui-result-lifecycle").unwrap();
        let mut runner = FakeRunner {
            output: GuiCommandOutput {
                exit_code: Some(0),
                timed_out: false,
                stdout: "caller can still read this artifact\n".to_string(),
                stderr: String::new(),
            },
            create_png: false,
            gui_state: None,
            frame_snapshot: None,
        };
        GuiTestPlan::new(
            GuiBackend::LinuxX11,
            workspace_root(),
            &scratch,
            GuiScenario::new("result-lifecycle", "fixture.el"),
        )
        .without_paint_proof()
        .with_env("NEOMACS_FAKE_TMP_WITNESS", "1")
        .run_with(
            &mut runner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .expect("fake GUI run writes its public artifacts")
    }

    let result = run_with_local_scratch();
    assert_eq!(result.status, GuiRunStatus::Passed);
    let manifest = result.artifacts.json.clone();
    let scratch_root = manifest
        .parent()
        .expect("backend-qualified artifact directory")
        .parent()
        .expect("owned scratch root")
        .to_path_buf();
    assert!(
        scratch_root.is_dir(),
        "result must retain its scratch owner"
    );
    assert!(manifest.is_file(), "manifest survives the temporary plan");
    let tmp_witness = PathBuf::from(std::fs::read_to_string(&result.artifacts.stdout).unwrap());
    let temporary_root = tmp_witness
        .parent()
        .expect("published TMPDIR")
        .to_path_buf();
    assert!(
        temporary_root.is_dir(),
        "result must retain its child TMPDIR"
    );
    assert_eq!(
        std::fs::read_to_string(&tmp_witness).unwrap(),
        "temporary child artifact\n"
    );

    drop(result);
    assert!(
        !temporary_root.exists(),
        "the child TMPDIR must retire with the last public result"
    );
    assert!(
        !scratch_root.exists(),
        "dropping the last public result removes successful scratch: {scratch_root:?}"
    );
}

struct FakeRunner {
    output: GuiCommandOutput,
    create_png: bool,
    gui_state: Option<String>,
    frame_snapshot: Option<(String, String)>,
}

impl GuiCommandRunner for FakeRunner {
    #[expect(
        clippy::disallowed_methods,
        reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
    )]
    fn run(
        &mut self,
        command: &neomacs_gui_tests::CommandSpec,
        artifacts: &GuiArtifactSet,
        _options: &GuiRunOptions,
    ) -> std::io::Result<GuiCommandOutput> {
        if self.create_png {
            std::fs::create_dir_all(artifacts.png.parent().expect("png should have parent"))?;
            std::fs::write(&artifacts.png, b"not png")?;
        }
        if let Some(gui_state) = &self.gui_state {
            std::fs::create_dir_all(
                artifacts
                    .gui_state
                    .parent()
                    .expect("gui state should have parent"),
            )?;
            std::fs::write(&artifacts.gui_state, gui_state)?;
        }
        if let Some((json, txt)) = &self.frame_snapshot {
            std::fs::create_dir_all(
                artifacts
                    .frame_snapshot_json
                    .parent()
                    .expect("frame snapshot should have parent"),
            )?;
            std::fs::write(&artifacts.frame_snapshot_json, json)?;
            std::fs::write(&artifacts.frame_snapshot_txt, txt)?;
        }
        let mut output = self.output.clone();
        if command.env_value("NEOMACS_FAKE_TMP_WITNESS") == Some("1") {
            let temporary_root =
                PathBuf::from(command.env_value("TMPDIR").expect("owned child TMPDIR"));
            let witness = temporary_root.join("fake-child-witness");
            std::fs::write(&witness, "temporary child artifact\n")?;
            output.stdout = witness.to_string_lossy().into_owned();
        }
        Ok(output)
    }
}
