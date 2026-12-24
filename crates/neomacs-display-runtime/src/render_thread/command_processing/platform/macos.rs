use crate::render_thread::RenderApp;
use crate::thread_comm::{ClipboardCommand, RenderCommand};
use neomacs_display_protocol::frame_time::EventTime;
use winit::event_loop::ActiveEventLoop;

pub(in super::super) fn prepare_command_processing(
    app: &mut RenderApp,
    _event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
) {
    // A menu was open while a recompute arrived: apply what waited for it
    // before anything queued behind it (GH #983 N2).
    app.macos_menu_bar.apply_held_plans();
}

pub(in super::super) fn pop_deferred_command(app: &mut RenderApp) -> Option<RenderCommand> {
    app.macos_menu_bar.pop_deferred_command()
}

pub(in super::super) fn prepare_held_clipboard(
    _app: &mut RenderApp,
    _event_loop: &dyn ActiveEventLoop,
) {
}

pub(in super::super) fn handle_clipboard(
    app: &mut RenderApp,
    command: ClipboardCommand,
    _event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
) {
    app.submit_generic_clipboard(command);
}

pub(in super::super) fn retry_pending_selections(
    _app: &mut RenderApp,
    _event_loop: &dyn ActiveEventLoop,
) {
}

pub(in super::super) fn flush_and_report_selections(
    _app: &mut RenderApp,
    _event_loop: &dyn ActiveEventLoop,
    _now: EventTime,
) {
}
