//! #1790: a redraw keeps the `mouse-face` highlight under a resting pointer.
//!
//! GNU 31.1 a360712c runs `frame_up_to_date_hook` after it updates a frame
//! (`XTframe_up_to_date` in xterm.c, `ns_frame_up_to_date` in nsterm.m).  The
//! hook notes the mouse highlight again at the last pointer position, so the
//! highlight does not wait for the next motion event.
#![cfg(target_os = "linux")]
#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use neomacs_gui_tests::{
    DisplayHarness, GuiArtifactSet, GuiBackend, GuiScenario, GuiTestPlan, HangCap, run_input_tool,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::Duration,
};

const HIGHLIGHT: [u8; 3] = [255, 0, 0];

/// Redraws to look at after the pointer came to rest.
const REDRAWS: usize = 5;

#[test]
fn neomacs_keeps_the_mouse_face_across_redraws() {
    let root = neomacs_infra::workspace_root();
    assert_highlight_survives("neomacs", &neomacs_test_env::neomacs_binary_path(&root));
}

/// The same contract on the GNU oracle.
#[test]
fn gnu_keeps_the_mouse_face_across_redraws() {
    assert_highlight_survives(
        "gnu",
        &neomacs_test_oracle::gnu::gnu_oracle().executable_path(),
    );
}

fn assert_highlight_survives(editor: &str, binary: &Path) {
    let root = neomacs_infra::workspace_root();
    let scratch = neomacs_test_env::TestScratchDir::new(&format!("gui-mouse-face-redraw-{editor}"))
        .expect("create owned GUI scratch");
    let display = DisplayHarness::Xvfb
        .start_session(&scratch)
        .expect("Xvfb session should start");
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        &root,
        &scratch,
        GuiScenario::new(
            editor,
            root.join("crates/neomacs-gui-tests/fixtures/mouse-face-redraw.el"),
        ),
    )
    .with_program(binary)
    .with_env("GDK_BACKEND", "x11");
    for (key, value) in display.env() {
        plan = plan.with_env(key, value);
    }
    plan.write_manifest().expect("write the GUI manifest");
    let files = GuiArtifactSet::new(&scratch, GuiBackend::LinuxX11, editor);
    let spec = plan.command_spec();
    let child = Command::new(&spec.program)
        .args(&spec.args)
        .envs(spec.env.iter().cloned())
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::null())
        .stdout(fs::File::create(&files.stdout).unwrap())
        .stderr(fs::File::create(&files.stderr).unwrap())
        .spawn()
        .unwrap_or_else(|error| panic!("start {editor}: {error}"));
    let mut editor = Editor {
        child,
        redraws: files.gui_state,
        // Not `files.png`: the editor may write its own readback there.
        png: scratch.join("window.png"),
        display: display.env().to_vec(),
        cap: HangCap::from_secs(50),
    };

    editor.wait_for_redraw_after(0);
    let window = editor.window();
    for x in ["60", "66"] {
        editor.xdotool(&["mousemove", "--window", &window, x, "40"]);
    }
    let shown = loop {
        match editor.highlighted_pixels(&window) {
            0 => editor.pause("show the highlight"),
            pixels => break pixels,
        }
    };

    // The pointer does not move from here on.
    let mut redraw = editor.redraws();
    let after: Vec<usize> = (0..REDRAWS)
        .map(|_| {
            redraw = editor.wait_for_redraw_after(redraw);
            editor.highlighted_pixels(&window)
        })
        .collect();
    assert_eq!(
        after, [shown; REDRAWS],
        "highlighted pixels after each redraw; {scratch:?}"
    );
}

struct Editor {
    child: Child,
    redraws: PathBuf,
    png: PathBuf,
    display: Vec<(String, String)>,
    cap: HangCap,
}

impl Editor {
    fn pause(&mut self, goal: &str) {
        if let Some(status) = self.child.try_wait().unwrap() {
            panic!("the editor exited ({status}) before it could {goal}");
        }
        self.cap.assert_not_expired(format!("could not {goal}"));
        thread::sleep(Duration::from_millis(20));
    }

    fn redraws(&self) -> u32 {
        // The file is empty for a moment while the editor rewrites it.
        fs::read_to_string(&self.redraws)
            .ok()
            .and_then(|count| count.trim().parse().ok())
            .unwrap_or(0)
    }

    fn wait_for_redraw_after(&mut self, previous: u32) -> u32 {
        loop {
            match self.redraws() {
                count if count > previous => return count,
                _ => self.pause("redraw"),
            }
        }
    }

    fn run_tool(&self, mut tool: Command) -> Output {
        tool.envs(self.display.iter().cloned());
        let name = format!("{tool:?}");
        let output = run_input_tool(tool, Duration::from_secs(15));
        assert!(output.status.success(), "{name}: {output:?}");
        output
    }

    fn xdotool(&self, args: &[&str]) -> String {
        let mut xdotool = Command::new("xdotool");
        xdotool.args(args);
        let output = self.run_tool(xdotool);
        String::from_utf8(output.stdout).expect("xdotool prints text")
    }

    fn window(&self) -> String {
        let pid = self.child.id().to_string();
        self.xdotool(&["search", "--onlyvisible", "--pid", &pid])
            .lines()
            .next()
            .expect("visible editor window")
            .to_owned()
    }

    fn highlighted_pixels(&self, window: &str) -> usize {
        let mut import = Command::new("import");
        import.args(["-window", window]).arg(&self.png);
        self.run_tool(import);
        image::open(&self.png)
            .expect("read the capture")
            .to_rgb8()
            .pixels()
            .filter(|pixel| pixel.0 == HIGHLIGHT)
            .count()
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
