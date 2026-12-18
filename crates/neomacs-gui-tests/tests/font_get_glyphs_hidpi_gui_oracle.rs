#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! GNU font.c's opened-font glyph extents and ftcrfont.c's identity CTM must
//! describe the same grid as actual display placement. Natural face heights
//! intentionally retain each editor's native DPI/opening-size differences.
#![cfg(target_os = "linux")]

use neomacs_gui_tests::{
    DisplayHarness, GuiArtifactSet, GuiBackend, GuiCommandRunner, GuiRunOptions, GuiScenario,
    GuiTestPlan, ProcessGuiCommandRunner, WaylandOutput, WestonDesktop, interaction::strip_ansi,
    start_weston_with_desktop,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const MONO_SHA256: &str = "b4a6c3e4faab8773f4ff761d56451646409f29abedd68f05d38c2df667d3c582";

struct Observation {
    engine: &'static str,
    height: u32,
    state: Value,
    raster: Value,
}

/// Infer the physical repeat from the PNG, independently of font APIs and
/// their coordinate domain. The only ink is the unchanged repeated-x row.
fn raster_grid(png: &Path) -> Value {
    let image = image::open(png).expect("actual frozen-frame PNG").to_rgb8();
    let rows: Vec<_> = (0..image.height().min(256))
        .filter(|&y| (0..image.width()).any(|x| image.get_pixel(x, y).0.iter().all(|&v| v < 128)))
        .collect();
    let top = *rows.first().expect("black repeated-x ink");
    let bottom = *rows.last().unwrap() + 1;
    let profile: Vec<u64> = (0..image.width())
        .map(|x| {
            (top..bottom)
                .map(|y| {
                    image
                        .get_pixel(x, y)
                        .0
                        .iter()
                        .map(|&v| 255 - u64::from(v))
                        .sum::<u64>()
                })
                .sum()
        })
        .collect();
    let left = profile.iter().position(|&ink| ink > 0).unwrap();
    let right = profile.iter().rposition(|&ink| ink > 0).unwrap();
    let ink = &profile[left..=right];
    assert!(
        ink.iter().any(|&value| value != ink[0]),
        "nonconstant x raster: {png:?}"
    );
    let stride = (1..=128.min(ink.len() / 16))
        .find(|&period| ink[..ink.len() - period] == ink[period..])
        .expect("exact repeated-x physical stride");
    json!({"image_pixels": [image.width(), image.height()], "stride": stride,
           "ink_bounds": [left, top, right + 1, bottom], "column_ink": ink})
}

fn observe(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    binary: &Path,
    environment: &[(String, String)],
    fontconfig: &Path,
    height: u32,
    native: bool,
) -> Observation {
    fs::create_dir_all(artifacts).unwrap();
    let backend = if native {
        GuiBackend::LinuxWayland
    } else {
        GuiBackend::LinuxX11
    };
    let files = GuiArtifactSet::new(&artifacts, backend, "font-get-glyphs-hidpi");
    let mut plan = GuiTestPlan::new(
        backend,
        root,
        &artifacts,
        GuiScenario::new(
            "font-get-glyphs-hidpi",
            root.join("crates/neomacs-gui-tests/fixtures/font-get-glyphs-hidpi.el"),
        ),
    )
    .with_program(binary)
    .with_env("FONTCONFIG_FILE", fontconfig.display().to_string())
    .with_env("GSETTINGS_BACKEND", "memory")
    .with_env("GDK_SCALE", "2")
    .with_env("GDK_DPI_SCALE", "1")
    .with_env("GDK_BACKEND", if native { "wayland" } else { "x11" })
    .with_env("HIDPI_GLYPHS_NATIVE", if native { "1" } else { "0" })
    .with_env("HIDPI_GLYPHS_HEIGHT", height.to_string())
    .with_env("HIDPI_GLYPHS_FINAL_PNG", files.png.display().to_string())
    .with_env(
        "NEOMACS_GUI_PRESENTATION_RECEIPT",
        artifacts.join("presentation.receipt").display().to_string(),
    )
    .with_env("NEOMACS_DEBUG_SURFACE_READBACK", "128")
    .with_env(
        "NEOMACS_DEBUG_SURFACE_READBACK_PNG",
        artifacts.join("surface.png").display().to_string(),
    )
    .with_env(
        "NEOMACS_DEBUG_SURFACE_READBACK_SERIAL_FILE",
        artifacts.join("readback.serial").display().to_string(),
    );
    if native {
        plan = plan
            .with_env("WAYLAND_DEBUG", "client")
            .with_env("RUST_LOG", "debug");
    }
    for (key, value) in environment {
        plan = plan.with_env(key, value);
    }
    let files = plan.write_manifest().unwrap();
    let mut command = plan.command_spec();
    // CommandSpec records assigned variables. env -u also removes inherited
    // scale overrides without mutating the test process or shared runner.
    let mut args: Vec<String> = [
        "-u",
        "WINIT_X11_SCALE_FACTOR",
        "-u",
        "WINIT_HIDPI_FACTOR",
        "-u",
        "LD_PRELOAD",
        "-u",
        "WAYLAND_SOCKET",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    args.push(command.program.display().to_string());
    args.extend(command.args);
    command.program = PathBuf::from("env");
    command.args = args;
    let output = ProcessGuiCommandRunner
        .run(
            &command,
            &files,
            &GuiRunOptions::with_timeout(Duration::from_secs(35)),
        )
        .unwrap();
    fs::write(&files.stdout, &output.stdout).unwrap();
    fs::write(&files.stderr, &output.stderr).unwrap();
    assert!(!output.timed_out, "readiness timeout: {files:?}");
    assert_eq!(output.exit_code, Some(0), "fixture failed: {files:?}");
    let mut state: Value = serde_json::from_slice(&fs::read(&files.gui_state).unwrap()).unwrap();
    assert!(state.get("failure").is_none(), "{state}; {files:?}");
    assert_eq!(state["native"], native);
    assert_eq!(state["requested_height"], height);
    assert_eq!(state["graphic"], true);
    assert_eq!(state["font_object"], true);
    assert_eq!(state["font_family"], "DejaVu Sans Mono");
    assert!(
        state["font_pixels"]
            .as_f64()
            .is_some_and(|pixels| pixels > 0.0)
    );
    assert_eq!(state["content"], format!("{}\n", "x".repeat(32)));
    assert_eq!(state["positions"].as_array().unwrap().len(), 33);
    assert!(
        state["positions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|position| position[2] == state["positions"][0][2]),
        "the 32x run must stay on one row: {state}"
    );
    assert!(state["stable_repeats"].as_u64().unwrap() >= 2);
    let font = neomacs_test_fonts::desktop_fonts()
        .directory()
        .join("DejaVuSansMono.ttf");
    let actual_font = Path::new(state["font_file"].as_str().unwrap());
    assert_eq!(
        fs::canonicalize(actual_font).unwrap(),
        fs::canonicalize(&font).unwrap()
    );
    let font_sha = neomacs_infra::inventory::sha256_hex(&fs::read(actual_font).unwrap());
    assert_eq!(font_sha, MONO_SHA256);
    state["font_sha256"] = json!(font_sha);
    if native {
        let proof = &state["presentation"];
        assert_eq!(state["frame_scale"], 2.0);
        assert_eq!(proof["scale"], 2);
        assert_eq!(proof["outcome"], "presented");
        assert!(proof["presented"].as_u64().unwrap() > proof["after"].as_u64().unwrap());
        assert_eq!(proof["serial"], proof["presented"]);
        assert_eq!(proof["content"], state["content"]);
        assert_eq!(proof["width"], state["frame_pixels"][0]);
        assert_eq!(proof["height"], state["frame_pixels"][1]);
        let snapshot: Value =
            serde_json::from_slice(&fs::read(&files.frame_snapshot_json).unwrap()).unwrap();
        let frame = &snapshot["frames"][0];
        assert_eq!(frame["presentation_id"], proof["after"]);
        assert_eq!(frame["frame_placement"]["frame"], proof["frame"]);
        assert_eq!(
            frame["font_pixel_size"].as_f64(),
            state["font_pixels"].as_f64()
        );
        let x = frame["char_fonts"]
            .as_object()
            .unwrap()
            .values()
            .find_map(|by_char| by_char.get("x"))
            .expect("real exact x placement");
        let selected = &frame["fonts"][x["resolved_font_id"].as_u64().unwrap().to_string()];
        assert_eq!(selected["identity"]["file_path"], state["font_file"]);
        assert_eq!(selected["identity"]["face_selector"], 0);
        assert_eq!(selected["identity"]["variation_coords"], json!([]));
        assert_eq!(
            selected["pixel_size"].as_f64(),
            state["font_pixels"].as_f64()
        );
        assert_eq!(x["glyph_id"], state["glyphs"][0][3]);
        let trace = format!("{}\n{}", output.stdout, output.stderr);
        let protocol = verify_wayland_scale_protocol_trace(&trace)
            .unwrap_or_else(|err| panic!("{err}: {files:?}"));
        fs::write(artifacts.join("scale-protocol.txt"), protocol).unwrap();
    }
    let raster = raster_grid(&files.png);
    let scale = state["frame_scale"].as_f64().unwrap();
    for axis in 0..2 {
        assert_eq!(
            raster["image_pixels"][axis].as_f64().unwrap(),
            state["frame_pixels"][axis].as_f64().unwrap() * scale,
            "physical capture domain: {files:?}"
        );
    }
    fs::write(
        artifacts.join("observation.json"),
        serde_json::to_vec_pretty(&json!({"state": &state, "raster": &raster})).unwrap(),
    )
    .unwrap();
    Observation {
        engine: if native { "neo" } else { "gnu" },
        height,
        state,
        raster,
    }
}

fn assert_one_grid(observation: &Observation) {
    let Observation {
        engine,
        height,
        state,
        raster,
    } = observation;
    let glyph = &state["glyphs"][0];
    let advance = glyph[4].as_f64().unwrap();
    assert!(advance > 0.0);
    let run = state["run_glyphs"].as_array().unwrap();
    assert_eq!(run.len(), 32);
    for (index, entry) in run.iter().enumerate() {
        assert_eq!(entry[0], index);
        assert_eq!(entry[1], index);
        assert_eq!(entry[2], u32::from('x'));
        assert_eq!(
            &entry.as_array().unwrap()[3..],
            &glyph.as_array().unwrap()[3..]
        );
    }
    assert_eq!(
        state["run_pixels"][0].as_f64().unwrap(),
        advance * 32.0,
        "{engine} natural height {height}: opened-font glyph advances must equal the complete displayed 32x run; state={state}"
    );
    let positions = state["positions"].as_array().unwrap();
    for pair in positions.windows(2) {
        assert_eq!(
            pair[1][1].as_f64().unwrap() - pair[0][1].as_f64().unwrap(),
            advance,
            "{engine} height {height}: font-get-glyphs must describe actual position deltas"
        );
    }
    assert_eq!(
        raster["stride"].as_f64().unwrap(),
        advance * state["frame_scale"].as_f64().unwrap(),
        "{engine} height {height}: physical raster stride must match opened-font advance at the actual surface scale"
    );
}

#[test]
fn opened_font_glyphs_match_layout_and_raster_at_native_scale_two() {
    let mut run_scratch = Vec::new();
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-font-get-glyphs-hidpi-gui-oracle")
        .expect("create owned GUI scratch");
    let fontconfig = crate::desktop_font_pins::desktop_font_fontconfig(&artifacts);
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "requires the pinned checked GNU oracle"
    );
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let mut observations = Vec::new();
    for height in [113, 120] {
        let run_scratch_1 = neomacs_test_env::TestScratchDir::new(&format!(
            "gui-font_get_glyphs_hidpi_gui_oracle-{}",
            format!("gnu-{height}")
        ))
        .expect("create owned GUI run scratch");
        run_scratch.push(run_scratch_1.clone());
        let session = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(artifacts.join(format!("gnu-session-{height}")))
            .unwrap();
        observations.push(observe(
            &root,
            &run_scratch_1,
            &oracle.executable_path(),
            session.env(),
            &fontconfig,
            height,
            false,
        ));
    }
    for height in [113, 120] {
        let run_scratch_2 = neomacs_test_env::TestScratchDir::new(&format!(
            "gui-font_get_glyphs_hidpi_gui_oracle-{}",
            format!("neo-{height}")
        ))
        .expect("create owned GUI run scratch");
        run_scratch.push(run_scratch_2.clone());
        let session = start_weston_with_desktop(
            &artifacts.join(format!("neo-session-{height}")),
            WaylandOutput::HiDpi4k,
            WestonDesktop::Solid,
        )
        .unwrap();
        observations.push(observe(
            &root,
            &run_scratch_2,
            &binary,
            session.env(),
            &fontconfig,
            height,
            true,
        ));
    }
    let openings: Vec<_> = observations
        .iter()
        .map(|observation| {
            json!({"engine": observation.engine, "requested_height": observation.height,
            "opened_pixels": observation.state["font_pixels"],
            "realized_height": observation.state["realized_height"]})
        })
        .collect();
    fs::write(
        artifacts.join("opening-sizes.json"),
        serde_json::to_vec_pretty(&openings).unwrap(),
    )
    .unwrap();
    assert!(
        observations
            .iter()
            .any(|observation| observation.engine == "neo"
                && observation.state["font_pixels"].as_f64() == Some(16.0)),
        "natural heights must exercise the sensitive 16px Neo font; actual openings={openings:?}"
    );
    // All font, identity, real 2x and final-content readiness controls above run
    // before the behavioral equality that is RED on the frozen D app.
    for observation in &observations {
        assert_one_grid(observation);
    }
}

/// Extract the numeric object ID and trailing slice after `<object>#<id>` or
/// `<object>@<id>`. libwayland 1.22 (Ubuntu 24.04 CI) prints `@` while
/// libwayland 1.23+/1.26 prints `#` (and may colorize lines with ANSI escapes).
fn wayland_object_id_and_rest<'a>(text: &'a str, object: &str) -> Option<(u32, &'a str)> {
    let mut search = text;
    while let Some((_, after_name)) = search.split_once(object) {
        if let Some(after_sep) = after_name
            .strip_prefix('#')
            .or_else(|| after_name.strip_prefix('@'))
        {
            let digits = after_sep
                .bytes()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if digits > 0
                && let Ok(id) = after_sep[..digits].parse::<u32>()
            {
                return Some((id, &after_sep[digits..]));
            }
        }
        search = after_name;
    }
    None
}

fn verify_wayland_scale_protocol_trace(trace: &str) -> Result<String, String> {
    let stripped: Vec<_> = trace.lines().map(strip_ansi).collect();
    let primary = stripped
        .iter()
        .find_map(|line| {
            let (_, args) = line.split_once(".get_xdg_surface(")?;
            let (id, rest) = wayland_object_id_and_rest(args, "wl_surface")?;
            rest.starts_with(')').then_some(id)
        })
        .ok_or_else(|| "primary toplevel wl_surface".to_owned())?;
    if !stripped
        .iter()
        .any(|line| line.contains("raw=2 effective=2"))
    {
        return Err("actual native scale discovery".to_owned());
    }
    if !stripped.iter().any(|line| {
        wayland_object_id_and_rest(line, "wl_output")
            .is_some_and(|(_, rest)| rest.starts_with(".scale(2)"))
    }) {
        return Err("actual output scale2".to_owned());
    }
    if !stripped.iter().any(|line| {
        wayland_object_id_and_rest(line, "wl_surface")
            .is_some_and(|(id, rest)| id == primary && rest.starts_with(".set_buffer_scale(2)"))
    }) {
        return Err(format!("primary surface {primary} scale2"));
    }
    let protocol = stripped
        .iter()
        .filter(|line| {
            line.contains("raw=2 effective=2")
                || line.contains(".scale(2)")
                || line.contains(".set_buffer_scale(2)")
        })
        .map(AsRef::as_ref)
        .collect::<Vec<&str>>()
        .join("\n");
    Ok(protocol)
}

#[test]
fn wayland_scale_protocol_trace_accepts_libwayland_1_22_at_and_1_26_hash_ansi() {
    let libwayland_1_22 = "\
[100.001] wl_output@15.scale(2)
[100.002] -> xdg_wm_base@12.get_xdg_surface(new id xdg_surface@21, wl_surface@20)
DEBUG raw=2 effective=2
[100.003] -> wl_surface@20.set_buffer_scale(2)
";
    let protocol_1_22 =
        verify_wayland_scale_protocol_trace(libwayland_1_22).expect("libwayland 1.22 @ format");
    assert!(protocol_1_22.contains("wl_output@15.scale(2)"));
    assert!(protocol_1_22.contains("wl_surface@20.set_buffer_scale(2)"));

    let libwayland_1_26_ansi = "\
\x1b[32m[17:02:50.100]\x1b[0m \x1b[34mwl_output\x1b[35m#15\x1b[36m.scale\x1b[0m(2)
\x1b[32m[17:02:50.101]\x1b[0m -> \x1b[34mxdg_wm_base\x1b[35m#12\x1b[36m.get_xdg_surface\x1b[0m(new id xdg_surface#21, wl_surface#20)
DEBUG raw=2 effective=2
\x1b[32m[17:02:50.102]\x1b[0m -> \x1b[34mwl_surface\x1b[35m#20\x1b[36m.set_buffer_scale\x1b[0m(2)
";
    let protocol_1_26 = verify_wayland_scale_protocol_trace(libwayland_1_26_ansi)
        .expect("libwayland 1.26 # + ANSI format");
    assert!(protocol_1_26.contains("wl_output#15.scale(2)"));
    assert!(protocol_1_26.contains("wl_surface#20.set_buffer_scale(2)"));

    let wrong_surface = "\
[100.001] wl_output@15.scale(2)
[100.002] -> xdg_wm_base@12.get_xdg_surface(new id xdg_surface@21, wl_surface@20)
DEBUG raw=2 effective=2
[100.003] -> wl_surface@2.set_buffer_scale(2)
";
    assert!(
        verify_wayland_scale_protocol_trace(wrong_surface).is_err(),
        "must not match a different wl_surface ID"
    );
}
