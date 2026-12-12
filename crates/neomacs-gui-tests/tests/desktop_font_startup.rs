#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiRunResult, GuiRunStatus, GuiScenario, GuiTestPlan,
    ProcessGuiCommandRunner, WaylandOutput, WestonDesktop, start_weston_with_desktop,
};
use std::{fs, path::PathBuf, process::Command, time::Duration};

#[test]
// Prerequisites: requires release binary/pdump, Weston, glib-compile-schemas, Ubuntu Mono and DejaVu fonts.
fn command_line_font_drives_the_first_native_allocation() {
    let result = check_fixture_with_font(
        WaylandOutput::Standard,
        "command-line-font-startup",
        "startup-command-line-font.el",
        WestonDesktop::Solid,
        Some("DejaVu Sans Mono 16"),
    );
    let trace = fs::read_to_string(result.artifacts.stdout).unwrap();
    let initial = trace
        .lines()
        .find(|line| line.contains("creating primary window: emacs_pixels="))
        .expect("missing first native window allocation");
    // Opened DejaVu 16 is 13px wide: 80 text columns, 16px fringes, and
    // GNU's toolkit scroll bar (16 px, src/xfns.c:2393-2438) -- the same
    // constant the layout reserves, so the first frame is exactly 80
    // columns (80*13 + 16 + 16 = 1072).
    assert!(initial.contains("emacs_pixels=1072x"), "{initial}");
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(result.artifacts.gui_state).unwrap()).unwrap();
    // Native CSD must not shift the base used to snap inner dimensions.
    // This font requests GNU's 36 text rows (25 px each, minibuffer
    // included; frame.c gui_figure_window_size) plus the 77 px menu/tool
    // band: 900 + 77 = 977 pixels.
    assert!(initial.contains("emacs_pixels=1072x977"), "{initial}");
    // The host allocation is the outer window: 1072x977, including the
    // menu/tool band.  GNU's Gtk+ native height excludes that band
    // (src/frame.c:4401-4418), so the Lisp native frame is 977 - the
    // realized 77 px band = 900.  The old assertion compared the native
    // height to the host window and encoded the pre-GNU divergence.
    assert_eq!(state["native_width"], 1072);
    assert_eq!(state["outer_width"], 1072);
    assert_eq!(state["outer_height"], 977);
    assert_eq!(state["native_height"], 900);
    assert_eq!(
        state["native_height"].as_u64().unwrap() + 77,
        state["outer_height"].as_u64().unwrap(),
        "native height plus the realized menu/tool band is the host window"
    );
}

#[test]
// Prerequisites: requires release binary/pdump, Weston, glib-compile-schemas, Ubuntu Mono, DejaVu and SVG packages.
fn desktop_monospace_font_drives_initial_window_and_svg_metrics() {
    check_desktop_font_startup(WaylandOutput::Standard, "desktop-font-startup");
}

#[test]
// Prerequisites: requires release binary/pdump, Weston, glib-compile-schemas, Ubuntu Mono, DejaVu and SVG packages.
fn hidpi_desktop_font_preserves_initial_and_resized_column_grid() {
    check_desktop_font_startup(WaylandOutput::HiDpi4k, "desktop-font-startup-hidpi");
}

#[test]
// Prerequisites: requires release binary/pdump, Weston, glib-compile-schemas and Ubuntu Mono.
fn hidpi_scale_change_never_shrinks_the_logical_frame() {
    let result = check_fixture(
        WaylandOutput::HiDpi4k,
        "native-scale-startup",
        "native-scale-startup.el",
    );
    // Output scale discovery can happen before the Lisp fixture loads. Inspect
    // the real GUI-to-evaluator input boundary, including that startup interval.
    let trace = fs::read_to_string(result.artifacts.stdout).unwrap();
    let scale_two_resizes: Vec<_> = trace
        .lines()
        .filter(|line| {
            line.contains("input-bridge: received display event WindowResize")
                && line.contains("scale_factor: 2.0")
        })
        .collect();
    assert!(
        !scale_two_resizes.is_empty(),
        "must exercise native scale discovery"
    );
    for resize in scale_two_resizes {
        // Ubuntu Mono 13: 80 columns at 10 logical pixels plus 32px of chrome,
        // the scroll bar being GNU's 16 px toolkit default (src/xfns.c:2393-2438).
        // 10px is the cell fonts-ubuntu 0.869 (noble) realizes at 96 DPI; the
        // pre-0.869 9px font gave 752.
        assert!(
            resize.contains("width: 832,"),
            "scale discovery changed logical width: {resize}"
        );
    }
}

fn check_desktop_font_startup(output: WaylandOutput, scenario: &str) {
    let root = neomacs_infra::workspace_root();
    // This fixture requires svg-tag-mode before registering its exit timer.
    // Prepare its pinned packages in this worktree, independently of suite order.
    let packages: Vec<_> = [
        ("NEOMACS_GUI_SVG_LIB_DIR", "svg-lib"),
        ("NEOMACS_GUI_SVG_TAG_MODE_DIR", "svg-tag-mode"),
    ]
    .into_iter()
    .filter_map(|(variable, package)| std::env::var_os(variable).is_none().then_some(package))
    .collect();
    if !packages.is_empty() {
        let status = Command::new("bash")
            .arg(root.join("scripts/ci/setup-gui-test-packages.sh"))
            .args(packages)
            .current_dir(&root)
            .status()
            .expect("run pinned desktop-font SVG package setup");
        assert!(
            status.success(),
            "pinned desktop-font SVG package setup failed: {status}"
        );
    }
    check_fixture(output, scenario, "desktop-font-startup.el");
}

#[test]
// Prerequisites: requires release binary/pdump, Weston, glib-compile-schemas and Ubuntu Mono.
fn hidpi_native_configure_preserves_the_requested_column_grid() {
    check_fixture(
        WaylandOutput::HiDpi4k,
        "native-resize-increments-hidpi",
        "native-resize-increments.el",
    );
}

#[test]
// Prerequisites: requires release binary/pdump, Weston, glib-compile-schemas and Ubuntu Mono.
fn hidpi_decorated_fullscreen_restores_the_requested_column_grid() {
    check_fixture(
        WaylandOutput::HiDpi4k,
        "native-resize-decorations-hidpi",
        "native-resize-decorations.el",
    );
}

#[test]
// Prerequisites: requires release binary/pdump, Weston and Ubuntu Mono.
fn hidpi_8k_decorated_fullscreen_restores_the_requested_column_grid() {
    check_fixture(
        WaylandOutput::HiDpi8k,
        "native-resize-decorations-8k",
        "native-resize-decorations.el",
    );
}

#[test]
// Prerequisites: requires release binary/pdump, Weston presentation feedback and Ubuntu Mono.
fn hidpi_8k_fullscreen_after_confirmed_presentation() {
    let result = check_fixture(
        WaylandOutput::HiDpi8k,
        "native-resize-presented-8k",
        "native-resize-presented.el",
    );
    check_receipt_timestamp(&result);
}

#[test]
// Prerequisites: requires release binary/pdump, Weston presentation feedback and Ubuntu Mono.
fn hidpi_8k_slow_desktop_fullscreen_after_confirmed_presentation() {
    let result = check_fixture_with_desktop(
        WaylandOutput::HiDpi8k,
        "native-resize-presented-slow-8k",
        "native-resize-presented.el",
        WestonDesktop::DefaultPattern,
    );
    check_receipt_timestamp(&result);
}

fn check_receipt_timestamp(result: &GuiRunResult) {
    let receipt_path = result
        .artifacts
        .stdout
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("presentation.sexp");
    let receipt = fs::read_to_string(receipt_path).unwrap();
    let words: Vec<_> = receipt
        .trim()
        .trim_matches(['(', ')'])
        .split_whitespace()
        .collect();
    let field = |name: &str| -> u64 {
        words
            .windows(2)
            .find(|pair| pair[0] == name)
            .unwrap_or_else(|| panic!("missing {name} in {receipt}"))[1]
            .parse()
            .unwrap()
    };
    let seconds = field(":seconds");
    let timestamp = format!(
        ".presented({}, {}, {},",
        seconds >> 32,
        seconds & 0xffff_ffff,
        field(":nanoseconds")
    );
    let clock = format!(".clock_id({})", field(":clock-id"));
    // Compare against independent native protocol traffic, not the renderer's
    // own confirmation log or a timestamp recomputed from its scheduler clock.
    // libwayland 1.26 colorizes the dump and separates a method name from its
    // argument list with a reset, so probe the stripped line (the runner's
    // 1.22 prints plain).
    let wire = fs::read_to_string(&result.artifacts.stderr).unwrap();
    let wire: Vec<String> = wire
        .lines()
        .map(|line| neomacs_gui_tests::interaction::strip_ansi(line).into_owned())
        .collect();
    assert!(
        wire.iter()
            .any(|line| line.contains("wp_presentation_feedback") && line.contains(&timestamp)),
        "receipt timestamp absent from native Presented events: {receipt}"
    );
    assert!(
        wire.iter()
            .any(|line| line.contains("wp_presentation") && line.contains(&clock)),
        "receipt clock absent from native ClockId events: {receipt}"
    );
}

fn check_fixture(output: WaylandOutput, scenario: &str, fixture: &str) -> GuiRunResult {
    check_fixture_with_desktop(output, scenario, fixture, WestonDesktop::Solid)
}

fn check_fixture_with_desktop(
    output: WaylandOutput,
    scenario: &str,
    fixture: &str,
    desktop: WestonDesktop,
) -> GuiRunResult {
    check_fixture_with_font(output, scenario, fixture, desktop, None)
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn check_fixture_with_font(
    output: WaylandOutput,
    scenario: &str,
    fixture: &str,
    desktop: WestonDesktop,
    font: Option<&str>,
) -> GuiRunResult {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-desktop-font-startup")
        .expect("create owned GUI scratch");
    let receipt = artifacts.join("presentation.sexp");
    match fs::remove_file(&receipt) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("remove previous presentation receipt: {error}"),
    }
    let schemas = artifacts.join("desktop-font-startup-schemas");
    fs::create_dir_all(&schemas).unwrap();
    fs::copy(
        root.join("crates/neomacs-gui-tests/fixtures/desktop-fonts.gschema.xml"),
        schemas.join("desktop-fonts.gschema.xml"),
    )
    .unwrap();
    assert!(
        Command::new("glib-compile-schemas")
            .arg(&schemas)
            .status()
            .unwrap()
            .success()
    );
    let fontconfig = crate::desktop_font_pins::desktop_font_fontconfig(&artifacts);
    let backend = GuiBackend::LinuxWayland;
    let session = start_weston_with_desktop(&artifacts, output, desktop).unwrap();
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let mut plan = GuiTestPlan::new(
        backend,
        &root,
        &artifacts,
        GuiScenario::new(
            scenario,
            root.join("crates/neomacs-gui-tests/fixtures").join(fixture),
        ),
    )
    .with_program(binary)
    .with_env("FONTCONFIG_FILE", fontconfig.to_string_lossy())
    .with_env("WAYLAND_DEBUG", "client")
    .with_env(
        "NEOMACS_GUI_PRESENTATION_RECEIPT",
        receipt.to_string_lossy(),
    )
    // Scale startup assertions include the public GUI input stream before
    // Lisp loads. Do not let the invoking shell silently disable that trace.
    .with_env("RUST_LOG", "debug")
    .with_env("GSETTINGS_SCHEMA_DIR", schemas.to_string_lossy())
    .with_env("GSETTINGS_BACKEND", "memory");
    if let Some(font) = font {
        plan = plan.with_args([
            "-Q".into(),
            format!("--font={font}"),
            "-l".into(),
            root.join("crates/neomacs-gui-tests/fixtures")
                .join(fixture)
                .to_string_lossy()
                .into_owned(),
        ]);
    }
    for (key, value) in session.env() {
        plan = plan.with_env(key.clone(), value.clone());
    }
    for key in ["NEOMACS_GUI_SVG_LIB_DIR", "NEOMACS_GUI_SVG_TAG_MODE_DIR"] {
        if let Ok(value) = std::env::var(key) {
            plan = plan.with_env(key, value);
        }
    }
    plan = plan.with_svg_packages();
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            // The presentation fixture advances only on compositor receipts;
            // 60 s bounds all four stages plus startup/teardown at 8K.
            GuiRunOptions::with_timeout(Duration::from_secs(60)),
        )
        .unwrap();
    let editor_state = neomacs_gui_tests::last_editor_state_line(&result.artifacts.stderr);
    assert!(
        !result.timed_out,
        "{result:#?}\nlast editor state: {editor_state}"
    );
    assert_eq!(
        result.exit_code,
        Some(0),
        "{result:#?}\nlast editor state: {editor_state}"
    );
    assert_eq!(
        result.status,
        GuiRunStatus::Passed,
        "{result:#?}\nlast editor state: {editor_state}"
    );
    result
}
