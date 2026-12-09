//! Per-test private Wayland compositor harness for `wayland-live-tests`.
//!
//! Each live compositor test spawns its own isolated headless Weston or labwc
//! process with a unique `XDG_RUNTIME_DIR` / `WAYLAND_DISPLAY` socket so the
//! suite runs safely under `--test-threads num-cpus` without sharing a
//! compositor across parallel test processes.

use neomacs_infra::display::{
    DisplaySession, WaylandOutput, start_labwc_headless, start_weston_headless,
};
use neomacs_test_env::TestScratchDir;

/// Owns a private headless compositor for the lifetime of a single nextest
/// test process.
///
/// Field declaration order is load-bearing: `_session` drops before `_scratch`
/// so the compositor is killed/reaped and its `RuntimeDirectory` removed before
/// the parent scratch directory is cleaned up.
pub(crate) struct PrivateWaylandCompositor {
    _session: DisplaySession,
    _scratch: TestScratchDir,
}

impl PrivateWaylandCompositor {
    pub(crate) fn start_weston(test_slug: &str) -> Self {
        Self::assert_process_per_test();
        let scratch = TestScratchDir::new(test_slug).expect("allocate Wayland test scratch dir");
        let session = start_weston_headless(&scratch, WaylandOutput::Standard)
            .expect("start private headless Weston compositor for wayland-live-tests");
        Self::bind_env(scratch, session)
    }

    pub(crate) fn start_labwc(test_slug: &str) -> Self {
        Self::assert_process_per_test();
        let scratch = TestScratchDir::new(test_slug).expect("allocate Wayland test scratch dir");
        let session = start_labwc_headless(&scratch)
            .expect("start private headless labwc compositor for wayland-live-tests");
        Self::bind_env(scratch, session)
    }

    fn assert_process_per_test() {
        assert_eq!(
            std::env::var("NEXTEST_EXECUTION_MODE").as_deref(),
            Ok("process-per-test"),
            "PrivateWaylandCompositor mutates process-global Wayland env vars and requires `cargo nextest run` process-per-test isolation"
        );
    }

    fn bind_env(scratch: TestScratchDir, session: DisplaySession) -> Self {
        let xdg_runtime_dir = session
            .env()
            .iter()
            .find(|(k, _)| k == "XDG_RUNTIME_DIR")
            .map(|(_, v)| v.as_str())
            .expect("private Wayland session must publish XDG_RUNTIME_DIR");
        let wayland_display = session
            .env()
            .iter()
            .find(|(k, _)| k == "WAYLAND_DISPLAY")
            .map(|(_, v)| v.as_str())
            .expect("private Wayland session must publish WAYLAND_DISPLAY");

        // SAFETY: Verified `NEXTEST_EXECUTION_MODE == "process-per-test"` above,
        // so this test owns its OS process, and this runs at the very start of
        // the test before winit or wgpu spawns worker threads. We intentionally
        // do not restore the environment on Drop (wgpu/Mesa threads may still
        // be alive, and the process exits right after the test finishes).
        unsafe {
            std::env::set_var("XDG_RUNTIME_DIR", xdg_runtime_dir);
            std::env::set_var("WAYLAND_DISPLAY", wayland_display);
            std::env::remove_var("DISPLAY");
        }

        Self {
            _session: session,
            _scratch: scratch,
        }
    }
}
