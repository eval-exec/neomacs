mod platform;

use super::RenderApp;
use crate::thread_comm::{ClipboardCommand, LifecycleCommand, RenderCommand, WindowCommand};
use neomacs_display_protocol::frame_time::EventTime;
use winit::event_loop::ActiveEventLoop;

impl RenderApp {
    /// Process pending commands from Emacs.
    pub(super) fn process_commands(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        now: EventTime,
    ) -> bool {
        self.process_commands_impl(Some((event_loop, now)))
    }

    /// Process pending commands outside an event loop.
    ///
    /// Only tests construct the render state without one.
    #[cfg(test)]
    pub(super) fn process_commands_for_test(&mut self) -> bool {
        self.process_commands_impl(None)
    }

    fn process_commands_impl(
        &mut self,
        event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
    ) -> bool {
        platform::prepare_command_processing(self, event_loop_now);
        let mut should_exit = false;
        if self.image_metadata.shutdown_requested() {
            tracing::info!("Render thread observed out-of-band shutdown request");
            self.lifecycle_flags
                .request_shutdown(super::state::RenderShutdownReason::EvaluatorShutdown);
            should_exit = true;
        }

        while let Some(cmd) = self.pop_next_command() {
            if self.dispatch_single_command(cmd, event_loop_now) {
                should_exit = true;
            }
        }

        should_exit
    }

    fn pop_next_command(&mut self) -> Option<RenderCommand> {
        self.startup_commands
            .pop_front()
            .or_else(|| platform::pop_deferred_command(self))
            .or_else(|| self.comms.cmd_rx.try_recv().ok())
    }

    fn dispatch_single_command(
        &mut self,
        cmd: RenderCommand,
        event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
    ) -> bool {
        let mut should_exit = false;
        match cmd {
            RenderCommand::Lifecycle(c) => match c {
                LifecycleCommand::Shutdown => {
                    tracing::info!("Render thread received shutdown command");
                    self.lifecycle_flags
                        .request_shutdown(super::state::RenderShutdownReason::EvaluatorShutdown);
                    should_exit = true;
                }
                LifecycleCommand::RunMainThreadTask(task) => {
                    let mut pump = RenderAppMainThreadPump {
                        app: self,
                        event_loop_now,
                        should_exit: &mut should_exit,
                    };
                    task.run(&mut pump);
                }
                LifecycleCommand::WakeMainThreadPump
                | LifecycleCommand::SuspendTty
                | LifecycleCommand::ResumeTty => {}
            },
            RenderCommand::Window(c) => {
                if matches!(c, WindowCommand::ScrollBlit { .. }) {
                    tracing::debug!("ScrollBlit ignored (full-frame rendering mode)");
                    return false;
                }
                self.handle_window(c);
            }
            RenderCommand::Asset(c) => self.handle_asset(c),
            #[cfg(feature = "neo-term")]
            RenderCommand::Terminal(c) => self.handle_terminal(c),
            RenderCommand::Ui(c) => self.handle_ui(c),
            RenderCommand::Config(c) => self.handle_config(c),
            RenderCommand::Clipboard(c) => self.handle_clipboard(c, event_loop_now),
        }
        should_exit
    }

    /// Serve CLIPBOARD while GPU startup holds every other command
    /// ([`crate::thread_comm::HeldCommandClass`]). The clipboard service
    /// exists from the native window on, so Lisp's selection queries during
    /// the first redisplay need not wait for the renderer.
    pub(super) fn serve_held_clipboard(
        &mut self,
        clipboard: ClipboardCommand,
        event_loop: &dyn ActiveEventLoop,
        now: EventTime,
    ) {
        platform::prepare_held_clipboard(self, event_loop);
        self.handle_clipboard(clipboard, Some((event_loop, now)));
    }

    /// Retry any platform selection announcements deferred while unfocused.
    pub(super) fn retry_pending_platform_selections(&mut self, event_loop: &dyn ActiveEventLoop) {
        platform::retry_pending_selections(self, event_loop);
    }

    /// Emit due trailing-edge platform selection announcements and report
    /// confirmed ownership loss to the evaluator.
    pub(super) fn flush_and_report_platform_selections(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        now: EventTime,
    ) {
        platform::flush_and_report_selections(self, event_loop, now);
    }

    fn handle_clipboard(
        &mut self,
        command: ClipboardCommand,
        event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
    ) {
        platform::handle_clipboard(self, command, event_loop_now);
    }

    fn submit_generic_clipboard(&mut self, command: ClipboardCommand) {
        match &self.clipboard {
            Ok(clipboard) => clipboard.submit(command),
            Err(err) => {
                let operation = command.operation();
                crate::clipboard::reject_command(
                    command,
                    &neomacs_display_protocol::SelectionError::Transport {
                        operation,
                        detail: err.clone(),
                    },
                )
            }
        }
    }
}

struct RenderAppMainThreadPump<'a, 'el> {
    app: &'a mut RenderApp,
    event_loop_now: Option<(&'el dyn ActiveEventLoop, EventTime)>,
    should_exit: &'a mut bool,
}

impl neomacs_display_protocol::MainThreadPump for RenderAppMainThreadPump<'_, '_> {
    fn pump_until_ready(&mut self, is_ready: &dyn Fn() -> bool) {
        while !is_ready() {
            if let Some(cmd) = self.app.pop_next_command() {
                if self.app.dispatch_single_command(cmd, self.event_loop_now) {
                    *self.should_exit = true;
                }
                continue;
            }
            if is_ready() {
                break;
            }
            match self.app.comms.cmd_rx.recv() {
                Ok(cmd) => {
                    if self.app.dispatch_single_command(cmd, self.event_loop_now) {
                        *self.should_exit = true;
                    }
                }
                Err(_) => break,
            }
        }
    }
}
