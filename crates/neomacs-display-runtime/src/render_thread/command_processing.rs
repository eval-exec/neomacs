use super::RenderApp;
use crate::thread_comm::{ClipboardCommand, LifecycleCommand, RenderCommand, WindowCommand};

impl RenderApp {
    /// Process pending commands from Emacs.
    pub(super) fn process_commands(&mut self) -> bool {
        let mut should_exit = false;

        while let Some(cmd) = self
            .startup_commands
            .pop_front()
            .or_else(|| {
                #[cfg(target_os = "macos")]
                {
                    self.macos_menu_bar.pop_deferred_command()
                }
                #[cfg(not(target_os = "macos"))]
                {
                    None
                }
            })
            .or_else(|| self.comms.cmd_rx.try_recv().ok())
        {
            match cmd {
                RenderCommand::Lifecycle(c) => {
                    if let LifecycleCommand::Shutdown = c {
                        tracing::info!("Render thread received shutdown command");
                        self.lifecycle_flags.request_shutdown(
                            super::state::RenderShutdownReason::EvaluatorShutdown,
                        );
                        should_exit = true;
                        continue;
                    }
                }
                RenderCommand::Window(c) => {
                    if matches!(c, WindowCommand::ScrollBlit { .. }) {
                        tracing::debug!("ScrollBlit ignored (full-frame rendering mode)");
                        continue;
                    }
                    self.handle_window(c);
                }
                RenderCommand::Asset(c) => self.handle_asset(c),
                #[cfg(feature = "neo-term")]
                RenderCommand::Terminal(c) => self.handle_terminal(c),
                RenderCommand::Ui(c) => self.handle_ui(c),
                RenderCommand::Config(c) => self.handle_config(c),
                RenderCommand::Clipboard(c) => self.handle_clipboard(c),
            }
        }

        should_exit
    }

    fn handle_clipboard(&mut self, command: ClipboardCommand) {
        match &self.clipboard {
            Ok(clipboard) => clipboard.submit(command),
            Err(err) => crate::clipboard::reject_command(command, err.clone()),
        }
    }
}
