use super::RenderApp;
use crate::thread_comm::{
    ClipboardCommand, ClipboardSelection, LifecycleCommand, RenderCommand, WindowCommand,
};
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
        // A menu was open while a recompute arrived: apply what waited for it
        // before anything queued behind it (GH #983 N2).
        #[cfg(target_os = "macos")]
        self.macos_menu_bar.apply_held_plans();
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
                RenderCommand::Clipboard(c) => self.handle_clipboard(c, event_loop_now),
            }
        }

        should_exit
    }

    fn handle_clipboard(
        &mut self,
        command: ClipboardCommand,
        event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
    ) {
        #[cfg(target_os = "linux")]
        if let Some(reader) = self
            .clipboard
            .as_ref()
            .ok()
            .and_then(|c| c.wayland_reader())
        {
            self.handle_wayland_selection(command, event_loop_now, &reader);
            return;
        }
        match &self.clipboard {
            Ok(clipboard) => clipboard.submit(command),
            Err(err) => crate::clipboard::reject_command(command, err.clone()),
        }
    }

    /// Serve one selection command on Winit's single per-seat device.
    ///
    /// Winit owns `wl_data_device` and `zwp_primary_selection_device_v1` for
    /// the process. Stores, disowns and ownership queries must run here, on
    /// the event-loop thread; only an incoming foreign transfer is handed to
    /// the pipe reader.
    #[cfg(target_os = "linux")]
    fn handle_wayland_selection(
        &mut self,
        command: ClipboardCommand,
        event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
        reader: &crate::clipboard::WinitWaylandClient,
    ) {
        if command.is_expired() {
            crate::clipboard::reject_command(
                command,
                "clipboard request expired before execution".to_owned(),
            );
            return;
        }
        let Some((event_loop, now)) = event_loop_now else {
            crate::clipboard::reject_command(
                command,
                "Wayland selection command requires the event loop".to_owned(),
            );
            return;
        };
        match command {
            ClipboardCommand::SetText {
                selection,
                text,
                reply,
                ..
            } => {
                let result = self.wayland_store_selection(
                    event_loop,
                    selection,
                    text.as_deref(),
                    now.into_instant(),
                );
                let _ = reply.send(result);
            }
            ClipboardCommand::GetText {
                selection,
                reply,
                expires_at,
                ..
            } => {
                self.wayland_read_selection(event_loop, reader, selection, expires_at, reply);
            }
            ClipboardCommand::GetOwnership {
                selection, reply, ..
            } => {
                let _ = reply.send(Ok(self.wayland_owner(event_loop, selection)));
            }
        }
    }

    /// Store or disown `selection` through Winit. Ownership of the candidate
    /// source comes back as an unforgeable token; rapid bursts swap the shared
    /// live payload in place and coalesce protocol re-announcements into one
    /// trailing-edge `set_selection` once the burst settles.
    #[cfg(target_os = "linux")]
    fn wayland_store_selection(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        selection: ClipboardSelection,
        text: Option<&str>,
        now: std::time::Instant,
    ) -> Result<(), String> {
        use crate::clipboard::wayland_selection::StorePlan;
        use winit::platform::wayland::{ActiveEventLoopExtWayland, SelectionError};

        if self.uses_private_primary(event_loop, selection) {
            self.wayland_private_primary.store(text);
            return Ok(());
        }
        let kind = wayland_selection(selection);
        match text {
            Some(text) => {
                let ownership = live_wayland_ownership(event_loop, kind);
                match self
                    .wayland_selections
                    .prepare_store(selection, text, ownership, now)
                {
                    StorePlan::Unchanged | StorePlan::CoalescedInPlace => Ok(()),
                    StorePlan::AnnounceNow { payload } => {
                        let send_data = build_wayland_send_data(payload.clone());
                        match event_loop.set_selection(kind, send_data) {
                            Ok(token) => {
                                self.wayland_selections.commit_announced(
                                    selection,
                                    token,
                                    text.to_owned(),
                                    payload,
                                    now,
                                );
                                Ok(())
                            }
                            Err(SelectionError::NoFocus) => {
                                // Wayland forbids owning a selection without seat
                                // input; background Lisp kills must not signal.
                                tracing::debug!(
                                    "Wayland selection store skipped: no focused seat input serial yet"
                                );
                                Ok(())
                            }
                            Err(err) => Err(format!("Wayland selection store: {err}")),
                        }
                    }
                }
            }
            None => match event_loop.clear_selection(kind) {
                // Winit releases our sources without a serial, so the local
                // value is cleared even while unfocused; only clearing the
                // compositor's selection needs focus.
                Ok(_released) => {
                    self.wayland_selections.clear(selection);
                    Ok(())
                }
                Err(err) => Err(format!("Wayland selection disown: {err}")),
            },
        }
    }

    /// Emit any due trailing-edge Wayland `set_selection` re-announcement so
    /// clipboard managers and XWayland observe the settled value after a burst.
    #[cfg(target_os = "linux")]
    pub(super) fn flush_pending_wayland_selections(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        now: std::time::Instant,
    ) {
        use crate::clipboard::wayland_selection::FlushPlan;
        use winit::platform::wayland::{ActiveEventLoopExtWayland, SelectionError};

        if !self
            .wayland_selections
            .next_flush_deadline()
            .is_some_and(|deadline| now >= deadline)
        {
            return;
        }
        for selection in [ClipboardSelection::Clipboard, ClipboardSelection::Primary] {
            if self.uses_private_primary(event_loop, selection) {
                continue;
            }
            let kind = wayland_selection(selection);
            let ownership = live_wayland_ownership(event_loop, kind);
            let FlushPlan::Announce { text, payload } = self
                .wayland_selections
                .prepare_flush(selection, ownership, now)
            else {
                continue;
            };
            let send_data = build_wayland_send_data(payload.clone());
            match event_loop.set_selection(kind, send_data) {
                Ok(token) => {
                    self.wayland_selections
                        .commit_announced(selection, token, text, payload, now);
                }
                Err(SelectionError::NoFocus) => {
                    self.wayland_selections
                        .settle_unfocused_flush(selection, now);
                }
                Err(err) => {
                    tracing::debug!(
                        ?selection,
                        "Wayland trailing selection announce skipped: {err}"
                    );
                    self.wayland_selections
                        .settle_unfocused_flush(selection, now);
                }
            }
        }
    }

    /// Answer `selection` on `reply`: the single local stored value while
    /// Winit reports this process as owning `selection` on the focused seat,
    /// else the focused seat's current offer.
    ///
    /// Ownership is a property of this process's outgoing source, never of an
    /// incoming offer. `selection_ownership` dispatches the events Winit
    /// already received, so a foreign takeover's `cancelled` clears ownership
    /// before it is trusted here. A foreign transfer completes on the reader
    /// thread and replies to the evaluator directly; this thread never waits
    /// for the selection owner.
    #[cfg(target_os = "linux")]
    fn wayland_read_selection(
        &mut self,
        event_loop: &dyn ActiveEventLoop,
        reader: &crate::clipboard::WinitWaylandClient,
        selection: ClipboardSelection,
        expires_at: std::time::Instant,
        reply: crossbeam_channel::Sender<
            Result<Option<neomacs_display_protocol::SelectionValue>, String>,
        >,
    ) {
        use neomacs_display_protocol::SelectionValue;
        use winit::platform::wayland::ActiveEventLoopExtWayland;

        if self.uses_private_primary(event_loop, selection) {
            let _ = reply.send(Ok(self.wayland_private_primary.load_option()));
            return;
        }
        let kind = wayland_selection(selection);
        let ownership = live_wayland_ownership(event_loop, kind);
        if let Some(text) = self.wayland_selections.local_text(selection, ownership) {
            let _ = reply.send(Ok(Some(SelectionValue::Decoded(text.to_owned()))));
            return;
        }
        // Not owned by this process on the focused seat: read the offer the
        // focused seat currently shows. The pipe reader owns the transfer and
        // applies the data-control fallback for CLIPBOARD when no offer is
        // observable.
        let offer = event_loop.selection_offer(kind);
        reader.start_read(selection, offer, expires_at, reply);
    }

    #[cfg(target_os = "linux")]
    fn wayland_owner(
        &self,
        event_loop: &dyn ActiveEventLoop,
        selection: ClipboardSelection,
    ) -> neomacs_display_protocol::SelectionOwner {
        use neomacs_display_protocol::SelectionOwner;
        use winit::platform::wayland::{ActiveEventLoopExtWayland, SelectionOwnership};

        if self.uses_private_primary(event_loop, selection) {
            return self.wayland_private_primary.owner();
        }
        match event_loop.selection_ownership(wayland_selection(selection)) {
            SelectionOwnership::Owned(_) => SelectionOwner::ThisProcess,
            SelectionOwnership::Foreign => SelectionOwner::OtherProcess,
            SelectionOwnership::None => SelectionOwner::None,
            SelectionOwnership::Unobservable => SelectionOwner::Unknown,
        }
    }

    /// True when the compositor advertises no PRIMARY protocol, so PRIMARY is
    /// process-local as in GTK3 / GNU `pgtkselect.c` on the same compositor.
    #[cfg(target_os = "linux")]
    fn uses_private_primary(
        &self,
        event_loop: &dyn ActiveEventLoop,
        selection: ClipboardSelection,
    ) -> bool {
        use winit::platform::wayland::{ActiveEventLoopExtWayland, Selection};

        selection == ClipboardSelection::Primary
            && !event_loop.selection_supported(Selection::Primary)
    }
}

#[cfg(target_os = "linux")]
fn wayland_selection(selection: ClipboardSelection) -> winit::platform::wayland::Selection {
    use winit::platform::wayland::Selection;

    match selection {
        ClipboardSelection::Clipboard => Selection::Clipboard,
        ClipboardSelection::Primary => Selection::Primary,
    }
}

#[cfg(target_os = "linux")]
fn live_wayland_ownership(
    event_loop: &dyn ActiveEventLoop,
    kind: winit::platform::wayland::Selection,
) -> crate::clipboard::wayland_selection::LiveOwnership<winit::platform::wayland::SelectionToken> {
    use crate::clipboard::wayland_selection::LiveOwnership;
    use winit::platform::wayland::{ActiveEventLoopExtWayland, SelectionOwnership};

    match event_loop.selection_ownership(kind) {
        SelectionOwnership::Owned(token) => LiveOwnership::Owned(token),
        SelectionOwnership::Foreign | SelectionOwnership::None => LiveOwnership::NotOwned,
        SelectionOwnership::Unobservable => LiveOwnership::Unobservable,
    }
}

#[cfg(target_os = "linux")]
fn build_wayland_send_data(
    payload: crate::clipboard::wayland_selection::LiveSelectionPayload,
) -> Box<dyn winit::data_transfer::DataTransferSend> {
    use crate::clipboard::wayland_selection::LiveSelectionPayload;
    use winit::data_transfer::{DataTransferSendBuilder, SendData, TypeHint};

    DataTransferSendBuilder::new(payload)
        .with_type(TypeHint::Plaintext, |payload: &LiveSelectionPayload, _| {
            Some(SendData::SharedBytes(payload.snapshot()))
        })
        .build()
}
