//! A kiosk-shell compositor sizes each toplevel at its first configure, so a
//! frame created there comes out at the output's size rather than the size Lisp
//! asked for. GNU publishes that configured size (`xg_frame_resized`,
//! `src/gtkutil.c` 1144-1171; PGTK `size_allocate`, `src/pgtkterm.c`
//! 5118-5131). Neomacs must report the same size even when a resize is queued
//! before the renderer is ready; otherwise the frame keeps its requested size
//! and draws into part of the window.
//!
//! The queued resize is the whole point. The Neomacs arm creates its frame and
//! resizes it through the server protocol while the first GPU startup is still
//! running, exactly as `daemon_frame_publishes_a_configured_size_emacs_does_not_assume`
//! does. The GNU arm runs the same `make-frame` + `set-frame-size` form on the
//! same compositor; GNU follows the compositor's size, so its value is stable
//! and is the reference Neomacs must match.
#![cfg(target_os = "linux")]

use crate::neomacsclient_frames::{DisplaySelection, Fixture, named_wayland_environment};
use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner,
};
use neomacs_infra::display::{
    DisplaySession, WestonBenchConfig, WestonBenchSession, WestonDesktop,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The kiosk-shell output every toplevel is configured to.
const OUTPUT: (u32, u32) = (1280, 800);

/// Create a frame and ask for 80x24 in one form. On a kiosk compositor the
/// resize arrives after the compositor already chose the output size, so the
/// frame must settle on that size. The Neomacs arm runs this through the
/// server protocol before the renderer is ready; the GNU arm runs it from
/// `--eval`, after its renderer is ready, where GNU follows the compositor.
const CREATE_AND_RESIZE: &str = "(progn \
     (setq chosen-size-frame \
           (make-frame '((visibility . t) (window-system . neo)))) \
     (set-frame-size chosen-size-frame 80 24) t)";

#[test]
// Prerequisites: fresh-built editor/client, the pinned GNU GUI oracle, Weston
// with Xwayland, and Vulkan.
fn kiosk_frame_takes_the_size_the_compositor_chose_like_gnu() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-compositor-chosen-size-oracle")
        .expect("create owned GUI scratch");
    std::fs::create_dir_all(&artifacts).unwrap();
    let session = WestonBenchSession::start(
        &artifacts.join("display"),
        WestonBenchConfig {
            width: OUTPUT.0,
            height: OUTPUT.1,
            xwayland: true,
            desktop: WestonDesktop::Kiosk,
        },
    )
    .expect("owned kiosk Weston with Xwayland is required");
    // A host without the pinned GNU oracle skips rather than fails: the plan
    // requires the capability, so the harness names what is missing instead of
    // this test reporting a Neomacs defect for an absent reference.
    let Some(reference) = observe_gnu(&root, &artifacts, &session) else {
        return;
    };
    // Anchor the reference first. A GNU arm that reported anything other than
    // the kiosk output is a broken oracle rather than a Neomacs defect, and
    // asserting the comparison first would report it as the frame's size.
    assert_eq!(
        reference, OUTPUT,
        "the GNU oracle must report the kiosk output"
    );
    let actual = observe_neomacs(&artifacts, session.display_session());
    assert_eq!(
        actual, reference,
        "the frame must take the size the compositor created its window at"
    );
    assert_eq!(actual, OUTPUT, "the kiosk output is 1280x800");
}

/// Run GNU's equivalent `make-frame` + `set-frame-size` under the shared kiosk
/// compositor and read back the size it settled on.
fn observe_gnu(
    root: &Path,
    artifacts: &neomacs_test_env::TestScratchDir,
    session: &WestonBenchSession,
) -> Option<(u32, u32)> {
    let scratch = neomacs_test_env::TestScratchDir::new("gui-compositor-chosen-size-gnu")
        .expect("create owned GUI run scratch");
    // This arm always compares against a live GNU, so the question is whether
    // an oracle resolves at all — not the harness's `Capability::GnuOracle`,
    // which follows `NEOVM_ORACLE_MODE` and reports none in `snapshot`, the
    // default. Requiring that capability would skip the comparison in the
    // default invocation, and a skipped comparison passes while running
    // neither editor.
    let Ok(oracle) = neomacs_test_oracle::gnu::try_gnu_oracle() else {
        return None;
    };
    let gnu = oracle.executable_path();
    // The frame is created on the current display, then asked for 80x24 while
    // the compositor keeps the size it chose; the wait covers mapping latency.
    let form = format!(
        "(progn \
           (let ((frame (make-frame '((visibility . t) (window-system . x))))) \
             (set-frame-size frame 80 24) \
             (let ((deadline (+ (float-time) 8))) \
               (while (and (< (float-time) deadline) \
                           (not (equal (frame-outer-width frame) {}))) \
                 (sleep-for 0.05))) \
             (princ (format \"COMPOSITOR-CHOSEN-SIZE size=%dx%d\\n\" \
                            (frame-outer-width frame) (frame-outer-height frame)) \
                    'external-debugging-output)) \
           (kill-emacs 0))",
        OUTPUT.0,
    );
    let mut plan = GuiTestPlan::new(
        GuiBackend::LinuxX11,
        root,
        &scratch,
        GuiScenario::new("compositor-chosen-size-gnu", PathBuf::new()),
    )
    .without_paint_proof()
    .with_program(gnu)
    .with_args(["-Q".to_string(), "--eval".to_string(), form])
    .with_env("GDK_BACKEND", "x11")
    .with_env("GSETTINGS_BACKEND", "memory");
    for (key, value) in session.env() {
        plan = plan.with_env(key, value);
    }
    let result = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(30)),
        )
        .unwrap();
    assert!(!result.timed_out, "GNU timed out: {result:#?}");
    assert_eq!(
        result.exit_code,
        Some(0),
        "GNU failed: {result:#?}; artifacts: {}",
        artifacts.display()
    );
    let stderr = std::fs::read_to_string(&result.artifacts.stderr).unwrap();
    Some(parse_reported_size(&stderr, "gnu"))
}

/// Create a frame and resize it through the server protocol while the first
/// GPU startup is still running, then poll until the frame settles on the size
/// the compositor chose. The queued resize is what the fix must survive; a
/// frame stuck at its requested size is the bug this test exists for.
fn observe_neomacs(
    _artifacts: &neomacs_test_env::TestScratchDir,
    display: &DisplaySession,
) -> (u32, u32) {
    let isolation = neomacs_test_env::TestScratchDir::bounded("gui-compositor-chosen-size-neo-")
        .expect("create bounded isolation");
    let scratch = neomacs_test_env::TestScratchDir::new("gui-compositor-chosen-size-neo")
        .expect("create owned GUI run scratch");
    let (environment, _) = named_wayland_environment(display);
    let mut fixture = Fixture::with_display_environment(
        display,
        isolation.path(),
        scratch,
        environment,
        DisplaySelection::FromEnvironment,
        None,
    );
    fixture.wait_for_socket();
    assert_eq!(fixture.evaluate(CREATE_AND_RESIZE), "t");
    // The poll shares this cap with each client eval, so a hung eval cannot
    // run out the helper's deadline after the cap has expired.
    let mut observed = String::new();
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
    while !deadline.is_expired() {
        observed = fixture.evaluate_within(
            "(list (frame-outer-width chosen-size-frame) \
                   (frame-outer-height chosen-size-frame))",
            &deadline,
        );
        if let Some(size) = parse_reply(&observed)
            && size == OUTPUT
        {
            return size;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    parse_reply(&observed).unwrap_or_else(|| {
        panic!(
            "Neomacs reported no frame size; last reply {observed:?}; artifacts: {}",
            fixture.artifacts.display()
        )
    })
}

/// Parse the `(WIDTH HEIGHT)` reply the Neomacs arm polls for.
fn parse_reply(reply: &str) -> Option<(u32, u32)> {
    let inner = reply.trim().strip_prefix('(')?.strip_suffix(')')?;
    let (width, height) = inner.split_once(' ')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

/// Parse the `COMPOSITOR-CHOSEN-SIZE size=WIDTHxHEIGHT` line the GNU arm prints
/// to its external debugging output.
fn parse_reported_size(stderr: &str, editor: &str) -> (u32, u32) {
    let line = stderr
        .lines()
        .find(|line| line.contains("COMPOSITOR-CHOSEN-SIZE"))
        .unwrap_or_else(|| panic!("{editor}: missing COMPOSITOR-CHOSEN-SIZE line: {stderr}"));
    let size = line
        .split_whitespace()
        .find_map(|field| field.strip_prefix("size="))
        .unwrap_or_else(|| panic!("{editor}: malformed size line: {line}"));
    let (width, height) = size.split_once('x').expect("size is WIDTHxHEIGHT");
    (width.parse().unwrap(), height.parse().unwrap())
}
