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
use std::ffi::OsString;

pub(crate) struct PrivateWaylandCompositor {
    prev_xdg_runtime_dir: Option<OsString>,
    prev_wayland_display: Option<OsString>,
    prev_display: Option<OsString>,
    _session: DisplaySession,
    _scratch: TestScratchDir,
}

impl PrivateWaylandCompositor {
    pub(crate) fn start_weston(test_slug: &str) -> Self {
        let scratch = TestScratchDir::new(test_slug).expect("allocate Wayland test scratch dir");
        let session = start_weston_headless(&scratch, WaylandOutput::Standard)
            .expect("start private headless Weston compositor for wayland-live-tests");
        Self::bind_env(scratch, session)
    }

    pub(crate) fn start_labwc(test_slug: &str) -> Self {
        let scratch = TestScratchDir::new(test_slug).expect("allocate Wayland test scratch dir");
        let session = start_labwc_headless(&scratch)
            .expect("start private headless labwc compositor for wayland-live-tests");
        Self::bind_env(scratch, session)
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

        let prev_xdg_runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
        let prev_wayland_display = std::env::var_os("WAYLAND_DISPLAY");
        let prev_display = std::env::var_os("DISPLAY");

        // SAFETY: `cargo nextest` runs each test in its own OS process, and
        // `PrivateWaylandCompositor` is constructed at the start of the test
        // before winit or wgpu spawns worker threads.
        unsafe {
            std::env::set_var("XDG_RUNTIME_DIR", xdg_runtime_dir);
            std::env::set_var("WAYLAND_DISPLAY", wayland_display);
            std::env::remove_var("DISPLAY");
        }

        Self {
            prev_xdg_runtime_dir,
            prev_wayland_display,
            prev_display,
            _session: session,
            _scratch: scratch,
        }
    }
}

impl Drop for PrivateWaylandCompositor {
    fn drop(&mut self) {
        // SAFETY: Restores the process environment after the test's event loop
        // has exited.
        unsafe {
            match &self.prev_xdg_runtime_dir {
                Some(val) => std::env::set_var("XDG_RUNTIME_DIR", val),
                None => std::env::remove_var("XDG_RUNTIME_DIR"),
            }
            match &self.prev_wayland_display {
                Some(val) => std::env::set_var("WAYLAND_DISPLAY", val),
                None => std::env::remove_var("WAYLAND_DISPLAY"),
            }
            match &self.prev_display {
                Some(val) => std::env::set_var("DISPLAY", val),
                None => std::env::remove_var("DISPLAY"),
            }
        }
    }
}
