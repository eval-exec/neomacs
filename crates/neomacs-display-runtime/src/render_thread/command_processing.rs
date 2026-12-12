use super::RenderApp;
use crate::thread_comm::{
    ClipboardCommand, ClipboardSelection, LifecycleCommand, RenderCommand, WindowCommand,
};
use winit::event_loop::ActiveEventLoop;

impl RenderApp {
    /// Process pending commands from Emacs.
    pub(super) fn process_commands(&mut self, event_loop: Option<&dyn ActiveEventLoop>) -> bool {
        let mut should_exit = false;

        while let Some(cmd) = self
            .startup_commands
            .pop_front()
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
                RenderCommand::Clipboard(c) => self.handle_clipboard(c, event_loop),
            }
        }

        should_exit
    }

    fn handle_clipboard(
        &mut self,
        command: ClipboardCommand,
        event_loop: Option<&dyn ActiveEventLoop>,
    ) {
        #[cfg(target_os = "linux")]
        if self.handle_winit_wayland_clipboard(&command, event_loop) {
            return;
        }
        match &self.clipboard {
            Ok(clipboard) => clipboard.submit_from_event_loop(command, event_loop),
            Err(err) => crate::clipboard::reject_command(command, err.clone()),
        }
    }

    /// CLIPBOARD on Wayland is owned by Winit's single `wl_data_device`.
    ///
    /// The clipboard worker cannot bind a second device, so stores, disowns,
    /// ownership and the local-text fast path run here on the event-loop
    /// thread. `set_clipboard` serves foreign `wl_data_source.send` requests
    /// from Winit's non-blocking calloop writer, and `clipboard_offer()`
    /// rounds the queue trip before snapshotting, so a foreign read forwarded
    /// to the worker sees the current selection. PRIMARY and its worker-held
    /// `zwp_primary_selection_device_v1` are untouched.
    ///
    /// Returns `true` when the command is answered here, `false` when it must
    /// go to the worker.
    #[cfg(target_os = "linux")]
    fn handle_winit_wayland_clipboard(
        &mut self,
        command: &ClipboardCommand,
        event_loop: Option<&dyn ActiveEventLoop>,
    ) -> bool {
        let Some(event_loop) = event_loop else {
            return false;
        };
        match &self.clipboard {
            Ok(clipboard) if clipboard.uses_winit_wayland_device() => {}
            _ => return false,
        }

        match command {
            ClipboardCommand::SetText {
                selection: ClipboardSelection::Clipboard,
                text,
                reply,
                ..
            } => {
                let result = match text {
                    Some(text) => match store_winit_clipboard(event_loop, text) {
                        Ok(()) => {
                            self.clipboard_local_text = Some(text.clone());
                            Ok(())
                        }
                        Err(StoreOutcome::NoSeatInput) => {
                            // Wayland forbids owning a selection without seat
                            // input; background Lisp kills must not signal.
                            tracing::debug!(
                                "Wayland clipboard store skipped: no seat input serial yet"
                            );
                            Ok(())
                        }
                        Err(StoreOutcome::Failed(err)) => Err(err),
                    },
                    None => {
                        self.clipboard_local_text = None;
                        match clear_winit_clipboard(event_loop) {
                            Ok(()) => Ok(()),
                            Err(StoreOutcome::NoSeatInput) => {
                                tracing::debug!(
                                    "Wayland clipboard disown skipped: no seat input serial yet"
                                );
                                Ok(())
                            }
                            Err(StoreOutcome::Failed(err)) => Err(err),
                        }
                    }
                };
                let _ = reply.send(result);
                true
            }
            ClipboardCommand::GetText {
                selection: ClipboardSelection::Clipboard,
                reply,
                ..
            } => {
                let Some(local) = self.local_clipboard_text(event_loop) else {
                    // Not ours (or no longer ours): read the compositor's
                    // current offer through the worker.
                    return false;
                };
                let _ = reply.send(Ok(Some(neomacs_display_protocol::SelectionValue::Decoded(
                    local.to_owned(),
                ))));
                true
            }
            ClipboardCommand::GetOwnership {
                selection: ClipboardSelection::Clipboard,
                reply,
                ..
            } => {
                let _ = reply.send(Ok(winit_clipboard_owner(event_loop)));
                true
            }
            _ => false,
        }
    }

    /// The stored CLIPBOARD text while Winit still reports this process as the
    /// owner. `clipboard_offer()` dispatches Winit's queue, so a foreign
    /// takeover's `cancelled` event has cleared that ownership before it is
    /// trusted here; a cached value cannot outlive the selection.
    #[cfg(target_os = "linux")]
    fn local_clipboard_text(&mut self, event_loop: &dyn ActiveEventLoop) -> Option<&str> {
        if self.clipboard_local_text.is_none() {
            return None;
        }
        use winit::platform::wayland::ActiveEventLoopExtWayland;
        // The snapshot is not used here; the call is the display sync that
        // makes Winit's ownership state current.
        let _ = event_loop.clipboard_offer();
        if !matches!(event_loop.clipboard(), Ok(Some(_))) {
            self.clipboard_local_text = None;
            return None;
        }
        self.clipboard_local_text.as_deref()
    }
}

/// Why a Winit clipboard store or disown produced no usable selection.
#[cfg(target_os = "linux")]
enum StoreOutcome {
    /// The seat has no input serial yet, so Wayland forbids the request.
    /// Background Lisp kills must not signal.
    NoSeatInput,
    Failed(String),
}

/// Store `text` on Winit's clipboard as the three text MIMEs Neomacs
/// advertises. Raw UTF-8 bytes are served for every MIME, matching the
/// previous worker source and GNU's verbatim wire bytes (#951).
#[cfg(target_os = "linux")]
fn store_winit_clipboard(event_loop: &dyn ActiveEventLoop, text: &str) -> Result<(), StoreOutcome> {
    use winit::data_transfer::{DataTransferSendBuilder, TypeHint};

    let bytes = text.as_bytes().to_vec();
    let send_data = DataTransferSendBuilder::new(bytes)
        .with_type(TypeHint::Plaintext, |bytes: &Vec<u8>, _| {
            Some(bytes.clone())
        })
        .build();
    match event_loop.set_clipboard(send_data) {
        Ok(()) => Ok(()),
        Err(winit::error::TransferError::NotSupported(_)) => Err(StoreOutcome::NoSeatInput),
        Err(err) => Err(StoreOutcome::Failed(format!(
            "Wayland clipboard store: {err}"
        ))),
    }
}

#[cfg(target_os = "linux")]
fn clear_winit_clipboard(event_loop: &dyn ActiveEventLoop) -> Result<(), StoreOutcome> {
    match event_loop.clear_clipboard() {
        Ok(()) => Ok(()),
        Err(winit::error::TransferError::NotSupported(_)) => Err(StoreOutcome::NoSeatInput),
        Err(err) => Err(StoreOutcome::Failed(format!(
            "Wayland clipboard disown: {err}"
        ))),
    }
}

#[cfg(target_os = "linux")]
fn winit_clipboard_owner(
    event_loop: &dyn ActiveEventLoop,
) -> neomacs_display_protocol::SelectionOwner {
    use neomacs_display_protocol::SelectionOwner;
    use winit::platform::wayland::ActiveEventLoopExtWayland;

    // Dispatch first: a foreign takeover's `cancelled` event must clear
    // Winit's ownership before it is reported, and the same snapshot tells
    // "another client" apart from "no selection".
    let offer = event_loop.clipboard_offer();
    match event_loop.clipboard() {
        Ok(Some(_)) => SelectionOwner::ThisProcess,
        Ok(None) => {
            if offer.is_some() {
                SelectionOwner::OtherProcess
            } else {
                SelectionOwner::None
            }
        }
        Err(_) => SelectionOwner::Unknown,
    }
}
