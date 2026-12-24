use super::super::PhysicalMonitorSizes;
use crate::render_thread::RenderApp;
use crate::thread_comm::MonitorInfo;
use neomacs_display_protocol::frame_time::EventTime;
use winit::event_loop::ActiveEventLoop;

#[derive(Default)]
pub(in super::super) struct PlatformMonitorMetadata;

#[derive(Default)]
pub(in crate::render_thread) struct PlatformMonitorTracker;

pub(in super::super) fn collect_native_monitors() -> Option<Vec<MonitorInfo>> {
    None
}

pub(in super::super) fn query_physical_sizes(
    _event_loop: &dyn ActiveEventLoop,
    _tracker: &mut PlatformMonitorTracker,
) -> PhysicalMonitorSizes {
    PhysicalMonitorSizes::default()
}

pub(in crate::render_thread) fn query_monitor_mm_by_native_id(
    _native_id: u64,
) -> Option<(i32, i32)> {
    None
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

pub(in super::super) fn on_resumed(_app: &mut RenderApp, _event_loop: &dyn ActiveEventLoop) {}

pub(in super::super) fn on_clipboard_initialized(_app: &mut RenderApp) {}

pub(in super::super) fn on_about_to_wait_start(_app: &mut RenderApp) {}

pub(in super::super) fn service_test_controls(_app: &mut RenderApp) {}

pub(in super::super) fn next_platform_deadline(
    _app: &RenderApp,
    _now: EventTime,
) -> Option<std::time::Instant> {
    None
}
