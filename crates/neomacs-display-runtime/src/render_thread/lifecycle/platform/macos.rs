use super::super::PhysicalMonitorSizes;
use crate::render_thread::RenderApp;
use crate::thread_comm::MonitorInfo;
use neomacs_display_protocol::frame_time::EventTime;
use winit::event_loop::ActiveEventLoop;

#[derive(Default)]
pub(in super::super) struct PlatformMonitorMetadata;

#[derive(Default)]
pub(crate) struct PlatformMonitorTracker;

pub(in super::super) fn collect_native_monitors() -> Option<Vec<MonitorInfo>> {
    let monitors = crate::render_thread::macos_monitors::collect_macos_monitors();
    (!monitors.is_empty()).then_some(monitors)
}

pub(in super::super) fn query_physical_sizes(
    _event_loop: &dyn ActiveEventLoop,
    _tracker: &mut PlatformMonitorTracker,
) -> PhysicalMonitorSizes {
    PhysicalMonitorSizes::default()
}

pub(in crate::render_thread) fn query_monitor_mm_by_native_id(
    native_id: u64,
) -> Option<(i32, i32)> {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayScreenSize(display: u32) -> objc2_core_foundation::CGSize;
    }
    let display_id = u32::try_from(native_id).ok()?;
    // SAFETY: `CGDisplayScreenSize` is a pure CoreGraphics query returning
    // physical millimeters (same call as GNU `src/nsfns.m:2003, 2826-2828`);
    // invalid IDs return zero size, which is filtered below. Truncation via
    // `as i32` matches GNU's C `(int)` / `make_fixnum` cast (`598.38 -> 598`,
    // `340.77 -> 340`).
    let size = unsafe { CGDisplayScreenSize(display_id) };
    if size.width.is_finite() && size.height.is_finite() && size.width > 0.0 && size.height > 0.0 {
        Some((size.width as i32, size.height as i32))
    } else {
        None
    }
}

pub(in super::super) fn preferred_primary_native_id(
    _metadata: &PlatformMonitorMetadata,
) -> Option<u64> {
    None
}

pub(in super::super) fn apply_monitor_workareas(
    _monitors: &mut [MonitorInfo],
    _metadata: &PlatformMonitorMetadata,
) {
}

pub(in super::super) fn monitor_topology_changed(
    _previous: &[MonitorInfo],
    _current: &[MonitorInfo],
) -> bool {
    true
}

pub(in super::super) fn on_resumed(app: &mut RenderApp, event_loop: &dyn ActiveEventLoop) {
    // winit has installed the AppKit application menu by the time surfaces are
    // requested; route its Quit command through Emacs.
    crate::render_thread::macos_quit_redirect::install_quit_menu(&app.comms.input_tx);
    app.macos_menu_bar.install(
        &app.comms.input_tx,
        &app.comms.cmd_rx,
        event_loop.create_proxy(),
    );
    app.frame_windows
        .install_macos_tool_bar(&app.comms.input_tx, event_loop.create_proxy());
    app.frame_windows
        .set_macos_tool_bar_modifier_policy(app.modifier_policy);
}

pub(in super::super) fn on_clipboard_initialized(app: &mut RenderApp) {
    if let Ok(clipboard) = &app.clipboard {
        app.macos_menu_bar.set_clipboard_sender(clipboard.sender());
        app.macos_services.install(clipboard.primary_text());
    }
}

pub(in super::super) fn on_about_to_wait_start(app: &mut RenderApp) {
    // An application Quit or Preferences that found a full input queue is
    // retried here rather than dropped or blocked on the AppKit main thread.
    crate::render_thread::macos_quit_redirect::deliver_pending_quit(&app.comms.input_tx);
    crate::render_thread::macos_quit_redirect::deliver_pending_preferences(&app.comms.input_tx);
}

pub(in super::super) fn service_test_controls(app: &mut RenderApp) {
    app.macos_menu_bar.service_test_control();
    crate::render_thread::macos_tool_bar::service_test_control(&mut app.frame_windows);
}

pub(in super::super) fn next_platform_deadline(
    _app: &RenderApp,
    now: EventTime,
) -> Option<std::time::Instant> {
    // Retry native application requests even when no new event arrives.
    let files_pending = crate::render_thread::macos_quit_redirect::deliver_pending_files();
    if files_pending
        || crate::render_thread::macos_quit_redirect::quit_is_pending()
        || crate::render_thread::macos_quit_redirect::preferences_is_pending()
    {
        const INPUT_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);
        Some(now.plus(INPUT_RETRY_INTERVAL).into_instant())
    } else {
        None
    }
}
