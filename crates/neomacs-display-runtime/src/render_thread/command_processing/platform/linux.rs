use crate::render_thread::RenderApp;
use crate::thread_comm::{ClipboardCommand, ClipboardSelection, RenderCommand};
use neomacs_display_protocol::frame_time::EventTime;
use winit::event_loop::ActiveEventLoop;

pub(in super::super) fn prepare_command_processing(
    app: &mut RenderApp,
    event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
) {
    if let Some((event_loop, _)) = event_loop_now {
        drain_wayland_selection_events(&mut app.wayland_selections, event_loop);
        // Report confirmed drain losses before queued reads can clear the lost
        // local offer; later lifecycle reports still catch a foreign owner that
        // did not send a Lost event.
        report_wayland_selection_loss(app, event_loop);
    }
}

pub(in super::super) fn pop_deferred_command(_app: &mut RenderApp) -> Option<RenderCommand> {
    None
}

pub(in super::super) fn prepare_held_clipboard(
    app: &mut RenderApp,
    event_loop: &dyn ActiveEventLoop,
) {
    drain_wayland_selection_events(&mut app.wayland_selections, event_loop);
    report_wayland_selection_loss(app, event_loop);
}

pub(in super::super) fn handle_clipboard(
    app: &mut RenderApp,
    command: ClipboardCommand,
    event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
) {
    if let Some(reader) = app.clipboard.as_ref().ok().and_then(|c| c.wayland_reader()) {
        handle_wayland_selection(app, command, event_loop_now, &reader);
        return;
    }
    app.submit_generic_clipboard(command);
}

pub(in super::super) fn retry_pending_selections(
    app: &mut RenderApp,
    event_loop: &dyn ActiveEventLoop,
) {
    retry_pending_wayland_selections(
        app,
        event_loop,
        neomacs_display_protocol::frame_time::observe_platform_now().into_instant(),
    );
}

pub(in super::super) fn flush_and_report_selections(
    app: &mut RenderApp,
    event_loop: &dyn ActiveEventLoop,
    now: EventTime,
) {
    flush_pending_wayland_selections(app, event_loop, now.into_instant());
    report_wayland_selection_loss(app, event_loop);
}

fn selection_refresh_client(app: &RenderApp) -> crate::clipboard::SelectionRefreshClient {
    match &app.clipboard {
        Ok(service) => service.selection_refresh(),
        Err(_) => crate::clipboard::SelectionRefreshClient::default(),
    }
}

/// Serve one selection command on Winit's single per-seat device.
///
/// Winit owns `wl_data_device` and `zwp_primary_selection_device_v1` for the
/// process. Stores, disowns and ownership queries must run here, on the
/// event-loop thread; only an incoming foreign transfer is handed to the pipe
/// reader.
fn handle_wayland_selection(
    app: &mut RenderApp,
    command: ClipboardCommand,
    event_loop_now: Option<(&dyn ActiveEventLoop, EventTime)>,
    reader: &crate::clipboard::WinitWaylandClient,
) {
    if command.is_expired() {
        crate::clipboard::reject_command(
            command,
            &neomacs_display_protocol::SelectionError::TimedOut { timeout_ms: 0 },
        );
        return;
    }
    let Some((event_loop, now)) = event_loop_now else {
        let operation = command.operation();
        let error = neomacs_display_protocol::SelectionError::Transport {
            operation,
            detail: "Wayland selection command requires the event loop".to_owned(),
        };
        crate::clipboard::reject_command(command, &error);
        return;
    };
    match command {
        ClipboardCommand::SetSelection {
            selection,
            offer,
            reply,
            ..
        } => {
            let result = wayland_store_selection(
                app,
                event_loop,
                selection,
                Some(offer),
                now.into_instant(),
            );
            let _ = reply.send(result);
        }
        ClipboardCommand::ClearSelection {
            selection, reply, ..
        } => {
            let result =
                wayland_store_selection(app, event_loop, selection, None, now.into_instant());
            let _ = reply.send(result);
        }
        ClipboardCommand::GetSelection {
            selection,
            request,
            reply,
            expires_at,
            ..
        } => {
            wayland_read_selection(
                app, event_loop, reader, selection, request, expires_at, reply,
            );
        }
        ClipboardCommand::GetExistence {
            selection, reply, ..
        } => {
            let _ = reply.send(Ok(wayland_existence(app, event_loop, selection)));
        }
        ClipboardCommand::GetOwnership {
            selection, reply, ..
        } => {
            let _ = reply.send(Ok(wayland_owner(app, event_loop, selection)));
        }
    }
}

/// Store or disown `selection` through Winit. Ownership of the candidate source
/// comes back as an unforgeable token; rapid bursts swap the shared live
/// payload in place and coalesce protocol re-announcements into one
/// trailing-edge `set_selection` once the burst settles.
fn wayland_store_selection(
    app: &mut RenderApp,
    event_loop: &dyn ActiveEventLoop,
    selection: ClipboardSelection,
    offer: Option<std::sync::Arc<neomacs_display_protocol::SelectionOfferData>>,
    now: std::time::Instant,
) -> Result<(), neomacs_display_protocol::SelectionError> {
    use crate::clipboard::wayland_selection::StorePlan;
    use neomacs_display_protocol::{SelectionError, SelectionOperation};
    use winit::platform::wayland::{
        ActiveEventLoopExtWayland, SelectionError as WinitSelectionError,
    };

    let (kind, slot) = match classify_wayland_selection(event_loop, &selection) {
        WaylandSelectionRoute::Native { kind, slot } => (kind, slot),
        WaylandSelectionRoute::Private => {
            app.wayland_private_selections.store(&selection, offer);
            return Ok(());
        }
    };
    let refresh = selection_refresh_client(app);
    match offer {
        Some(offer) => {
            let ownership = live_wayland_ownership(event_loop, kind);
            match app
                .wayland_selections
                .prepare_store(slot, offer.clone(), ownership, now)
            {
                StorePlan::Unchanged | StorePlan::CoalescedInPlace | StorePlan::Deferred => Ok(()),
                StorePlan::AnnounceNow { payload } => {
                    let send_data = build_wayland_send_data(
                        payload.clone(),
                        app.wayland_selections.live_generation(slot),
                        selection.clone(),
                        refresh,
                    );
                    match event_loop.set_selection(kind, send_data) {
                        Ok(token) => {
                            app.wayland_selections
                                .commit_announced(slot, token, offer, payload, ownership, now);
                            Ok(())
                        }
                        Err(WinitSelectionError::NoFocus) => {
                            // Wayland forbids owning a selection without a
                            // focused seat serial; background Lisp kills must
                            // not signal. Keep the offer locally and announce
                            // it on the next focused-seat retry.
                            app.wayland_selections.defer_unfocused(slot, offer, payload);
                            tracing::debug!(
                                "Wayland selection store deferred: no focused seat input serial yet"
                            );
                            Ok(())
                        }
                        Err(err) => Err(SelectionError::Transport {
                            operation: SelectionOperation::Set,
                            detail: format!("Wayland selection store: {err}"),
                        }),
                    }
                }
            }
        }
        None => match event_loop.clear_selection(kind) {
            // Winit releases our sources without a serial, so the local value
            // is cleared even while unfocused; only clearing the compositor's
            // selection needs focus.
            Ok(_released) => {
                app.wayland_selections.clear(slot);
                Ok(())
            }
            Err(err) => Err(SelectionError::Transport {
                operation: SelectionOperation::Clear,
                detail: format!("Wayland selection disown: {err}"),
            }),
        },
    }
}

/// Announce any offer stored while Wayland had no focused seat serial.
///
/// Called when a window gains focus; a successful store replaces the pending
/// local snapshot with the committed token-backed slot. If the compositor still
/// has no seat serial the offer stays pending and local reads keep serving it.
fn retry_pending_wayland_selections(
    app: &mut RenderApp,
    event_loop: &dyn ActiveEventLoop,
    now: std::time::Instant,
) {
    use crate::clipboard::wayland_selection::FlushPlan;
    use winit::platform::wayland::{ActiveEventLoopExtWayland, SelectionError};

    let refresh = selection_refresh_client(app);
    for selection in [ClipboardSelection::Clipboard, ClipboardSelection::Primary] {
        let WaylandSelectionRoute::Native { kind, slot } =
            classify_wayland_selection(event_loop, &selection)
        else {
            continue;
        };
        let ownership = live_wayland_ownership(event_loop, kind);
        let FlushPlan::Announce { offer, payload } = app
            .wayland_selections
            .prepare_pending_flush(slot, ownership)
        else {
            continue;
        };
        let send_data = build_wayland_send_data(
            payload.clone(),
            app.wayland_selections.live_generation(slot),
            selection.clone(),
            refresh.clone(),
        );
        match event_loop.set_selection(kind, send_data) {
            Ok(token) => {
                app.wayland_selections
                    .commit_announced(slot, token, offer, payload, ownership, now);
            }
            Err(SelectionError::NoFocus) => {
                tracing::debug!(
                    ?selection,
                    "Wayland pending selection announce still has no focused seat serial"
                );
            }
            Err(err) => {
                tracing::debug!(
                    ?selection,
                    "Wayland pending selection announce skipped: {err}"
                );
            }
        }
    }
}

/// Report a selection whose compositor ownership was taken by another client or
/// lost because our confirmed source vanished. Runs on the event-loop thread
/// where Winit's selection state can be observed.
fn report_wayland_selection_loss(app: &mut RenderApp, event_loop: &dyn ActiveEventLoop) {
    let wayland = app
        .clipboard
        .as_ref()
        .ok()
        .and_then(|clipboard| clipboard.wayland_reader())
        .is_some();
    if !wayland {
        return;
    }
    for selection in [ClipboardSelection::Clipboard, ClipboardSelection::Primary] {
        let WaylandSelectionRoute::Native { kind, slot } =
            classify_wayland_selection(event_loop, &selection)
        else {
            continue;
        };
        let ownership = live_wayland_ownership(event_loop, kind);
        if let Some(offer) = app.wayland_selections.take_lost_offer(slot, ownership) {
            app.comms
                .send_input(crate::thread_comm::InputEvent::SelectionLost {
                    selection: selection.clone(),
                    generation: offer.generation(),
                });
        }
    }
}

/// Emit any due trailing-edge Wayland `set_selection` re-announcement so
/// clipboard managers and XWayland observe the settled value after a burst.
fn flush_pending_wayland_selections(
    app: &mut RenderApp,
    event_loop: &dyn ActiveEventLoop,
    now: std::time::Instant,
) {
    use crate::clipboard::wayland_selection::FlushPlan;
    use winit::platform::wayland::{ActiveEventLoopExtWayland, SelectionError};

    if !app
        .wayland_selections
        .next_flush_deadline()
        .is_some_and(|deadline| now >= deadline)
    {
        return;
    }
    let refresh = selection_refresh_client(app);
    for selection in [ClipboardSelection::Clipboard, ClipboardSelection::Primary] {
        let WaylandSelectionRoute::Native { kind, slot } =
            classify_wayland_selection(event_loop, &selection)
        else {
            continue;
        };
        let ownership = live_wayland_ownership(event_loop, kind);
        let FlushPlan::Announce { offer, payload } =
            app.wayland_selections.prepare_flush(slot, ownership, now)
        else {
            continue;
        };
        let send_data = build_wayland_send_data(
            payload.clone(),
            app.wayland_selections.live_generation(slot),
            selection.clone(),
            refresh.clone(),
        );
        match event_loop.set_selection(kind, send_data) {
            Ok(token) => {
                app.wayland_selections
                    .commit_announced(slot, token, offer, payload, ownership, now);
            }
            Err(SelectionError::NoFocus) => {
                app.wayland_selections.settle_unfocused_flush(slot, now);
            }
            Err(err) => {
                tracing::debug!(
                    ?selection,
                    "Wayland trailing selection announce skipped: {err}"
                );
                app.wayland_selections.settle_unfocused_flush(slot, now);
            }
        }
    }
}

/// Answer `selection` on `reply`: the local stored offer while Winit reports
/// this process as owning `selection` on the focused seat, else the focused
/// seat's current offer.
fn wayland_read_selection(
    app: &mut RenderApp,
    event_loop: &dyn ActiveEventLoop,
    reader: &crate::clipboard::WinitWaylandClient,
    selection: ClipboardSelection,
    request: neomacs_display_protocol::SelectionRequest,
    expires_at: std::time::Instant,
    reply: crossbeam_channel::Sender<
        Result<neomacs_display_protocol::SelectionReply, neomacs_display_protocol::SelectionError>,
    >,
) {
    use neomacs_display_protocol::{
        SelectionAbsence, SelectionReply, SelectionRequest, TargetList,
    };
    use winit::platform::wayland::ActiveEventLoopExtWayland;

    let (kind, slot) = match classify_wayland_selection(event_loop, &selection) {
        WaylandSelectionRoute::Native { kind, slot } => (kind, slot),
        WaylandSelectionRoute::Private => {
            let _ = reply.send(Ok(app
                .wayland_private_selections
                .reply(&selection, &request)));
            return;
        }
    };
    let ownership = live_wayland_ownership(event_loop, kind);
    if let Some(offer) = app.wayland_selections.local_offer(slot, ownership) {
        match &request {
            SelectionRequest::Targets => {
                let targets = TargetList::new(
                    offer
                        .entries()
                        .iter()
                        .map(|entry| entry.advertised().clone()),
                );
                let _ = reply.send(Ok(SelectionReply::Targets(targets)));
                return;
            }
            SelectionRequest::Timestamp => {
                let _ = reply.send(Ok(SelectionReply::Absent(
                    SelectionAbsence::TargetUnavailable,
                )));
                return;
            }
            SelectionRequest::Target(target) => {
                if let Some(entry) = offer.entry_for(target) {
                    let _ = reply.send(Ok(SelectionReply::Data(
                        crate::clipboard::local_value_from_entry(entry, offer.decoded_text()),
                    )));
                    return;
                }
            }
        }
    }
    // Not owned locally for this target: read the offer the focused seat
    // currently shows. The pipe reader owns the transfer and applies the
    // data-control fallback for CLIPBOARD text reads when no offer is
    // observable.
    let offer = event_loop.selection_offer(kind);
    reader.start_read(selection, offer, request, expires_at, reply);
}

fn wayland_existence(
    app: &RenderApp,
    event_loop: &dyn ActiveEventLoop,
    selection: ClipboardSelection,
) -> neomacs_display_protocol::SelectionExistence {
    use neomacs_display_protocol::SelectionExistence;
    use winit::platform::wayland::{ActiveEventLoopExtWayland, SelectionOwnership};

    let (kind, slot) = match classify_wayland_selection(event_loop, &selection) {
        WaylandSelectionRoute::Native { kind, slot } => (kind, slot),
        WaylandSelectionRoute::Private => {
            return app.wayland_private_selections.existence(&selection);
        }
    };
    match event_loop.selection_ownership(kind) {
        SelectionOwnership::Owned(_) | SelectionOwnership::Foreign => {
            return SelectionExistence::Present;
        }
        SelectionOwnership::Unobservable => {
            if app.wayland_selections.has_local_offer(slot)
                || event_loop.selection_offer(kind).is_some()
            {
                return SelectionExistence::Present;
            }
            return SelectionExistence::Unknown;
        }
        SelectionOwnership::None => {
            if app.wayland_selections.has_pending(slot) {
                return SelectionExistence::Present;
            }
        }
    }
    if event_loop.selection_offer(kind).is_some() {
        SelectionExistence::Present
    } else {
        SelectionExistence::Absent
    }
}

fn wayland_owner(
    app: &RenderApp,
    event_loop: &dyn ActiveEventLoop,
    selection: ClipboardSelection,
) -> neomacs_display_protocol::SelectionOwner {
    use neomacs_display_protocol::SelectionOwner;
    use winit::platform::wayland::{ActiveEventLoopExtWayland, SelectionOwnership};

    let (kind, slot) = match classify_wayland_selection(event_loop, &selection) {
        WaylandSelectionRoute::Native { kind, slot } => (kind, slot),
        WaylandSelectionRoute::Private => {
            return app.wayland_private_selections.owner(&selection);
        }
    };
    match event_loop.selection_ownership(kind) {
        SelectionOwnership::Owned(_) => SelectionOwner::ThisProcess,
        SelectionOwnership::Foreign => SelectionOwner::OtherProcess,
        SelectionOwnership::None => {
            if app.wayland_selections.has_pending(slot) {
                SelectionOwner::ThisProcess
            } else {
                SelectionOwner::None
            }
        }
        SelectionOwnership::Unobservable => {
            if app.wayland_selections.has_local_offer(slot) {
                SelectionOwner::ThisProcess
            } else {
                SelectionOwner::Unknown
            }
        }
    }
}

/// Exhaustive routing of a Wayland selection request into either Winit's native
/// seat protocol or Neomacs's process-local selection store.
enum WaylandSelectionRoute {
    Native {
        kind: winit::platform::wayland::Selection,
        slot: crate::clipboard::wayland_selection::WaylandSlot,
    },
    Private,
}

/// Classify `selection` on Wayland: `CLIPBOARD` and compositor-supported
/// `PRIMARY` use Winit's native seat devices; `SECONDARY`, custom named
/// selections, and `PRIMARY` on compositors without `zwp_primary_selection_v1`
/// stay process-local, matching GTK3 / GNU `pgtkselect.c` on Wayland.
fn classify_wayland_selection(
    event_loop: &dyn ActiveEventLoop,
    selection: &ClipboardSelection,
) -> WaylandSelectionRoute {
    use crate::clipboard::wayland_selection::WaylandSlot;
    use winit::platform::wayland::{ActiveEventLoopExtWayland, Selection};

    let Some(slot) = WaylandSlot::from_selection(selection) else {
        return WaylandSelectionRoute::Private;
    };
    let kind = match slot {
        WaylandSlot::Clipboard => Selection::Clipboard,
        WaylandSlot::Primary => {
            if !event_loop.selection_supported(Selection::Primary) {
                return WaylandSelectionRoute::Private;
            }
            Selection::Primary
        }
    };
    WaylandSelectionRoute::Native { kind, slot }
}

fn live_wayland_ownership(
    event_loop: &dyn ActiveEventLoop,
    kind: winit::platform::wayland::Selection,
) -> crate::clipboard::wayland_selection::LiveOwnership<winit::platform::wayland::SelectionToken> {
    use crate::clipboard::wayland_selection::LiveOwnership;
    use winit::platform::wayland::{ActiveEventLoopExtWayland, SelectionOwnership};

    match event_loop.selection_ownership(kind) {
        SelectionOwnership::Owned(token) => LiveOwnership::Owned(token),
        SelectionOwnership::Foreign => LiveOwnership::Foreign,
        SelectionOwnership::None => LiveOwnership::NotOwned,
        SelectionOwnership::Unobservable => LiveOwnership::Unobservable,
    }
}

/// Drain Winit's outgoing selection settlement events into the Wayland
/// selection state machine.
fn drain_wayland_selection_events(
    selections: &mut crate::clipboard::wayland_selection::WaylandSelectionState<
        winit::platform::wayland::SelectionToken,
    >,
    event_loop: &dyn ActiveEventLoop,
) {
    use crate::clipboard::wayland_selection::{SlotEvent, WaylandSlot};
    use winit::platform::wayland::{ActiveEventLoopExtWayland, Selection, SelectionEvent};

    for event in event_loop.take_selection_events() {
        let slot = match event.selection() {
            Selection::Clipboard => WaylandSlot::Clipboard,
            Selection::Primary => WaylandSlot::Primary,
        };
        let token = event.token();
        let settlement = match event {
            SelectionEvent::Accepted { .. } => SlotEvent::Accepted(token),
            SelectionEvent::Rejected { surviving, .. } => SlotEvent::Rejected { token, surviving },
            SelectionEvent::Lost { .. } => SlotEvent::Lost(token),
        };
        selections.process_event(slot, settlement);
    }
}

#[derive(Debug)]
struct WaylandSendData {
    payload: crate::clipboard::wayland_selection::LiveSelectionPayload,
    current_generation: crate::clipboard::wayland_selection::LiveSelectionGeneration,
    mimes: Vec<winit::platform::wayland::MimeType>,
    selection: ClipboardSelection,
    refresh: crate::clipboard::SelectionRefreshClient,
}

impl winit::data_transfer::DataTransfer for WaylandSendData {
    fn for_each_available_type<'this>(
        &'this self,
        func: &'_ mut dyn FnMut(
            &'this dyn winit::data_transfer::TransferType,
        ) -> std::ops::ControlFlow<()>,
    ) {
        for mime in &self.mimes {
            if func(mime) == std::ops::ControlFlow::Break(()) {
                break;
            }
        }
    }
}

enum OfferServeResult {
    Data(std::sync::Arc<[u8]>),
    TargetUnavailable,
    RefreshFailed,
}

impl winit::data_transfer::DataTransferSend for WaylandSendData {
    fn data_for_type(
        &self,
        requested: &dyn winit::data_transfer::TransferType,
    ) -> Option<winit::data_transfer::SendData> {
        let snapshot = self.payload.snapshot();
        match self.serve_offer(&snapshot, requested) {
            OfferServeResult::Data(bytes) => {
                Some(winit::data_transfer::SendData::SharedBytes(bytes))
            }
            OfferServeResult::TargetUnavailable | OfferServeResult::RefreshFailed => None,
        }
    }
}

impl WaylandSendData {
    fn serve_offer(
        &self,
        offer: &std::sync::Arc<neomacs_display_protocol::SelectionOfferData>,
        requested: &dyn winit::data_transfer::TransferType,
    ) -> OfferServeResult {
        if offer.request_time() {
            let live_generation = self.current_generation.current();
            let generation = if live_generation.is_unspecified() {
                offer.generation()
            } else {
                live_generation
            };
            let Some(refreshed) = self.refresh.refresh(&self.selection, generation) else {
                return OfferServeResult::RefreshFailed;
            };
            serve_offer_bytes(&refreshed, requested)
                .map_or(OfferServeResult::TargetUnavailable, OfferServeResult::Data)
        } else {
            serve_offer_bytes(offer, requested)
                .map_or(OfferServeResult::TargetUnavailable, OfferServeResult::Data)
        }
    }
}

fn serve_offer_bytes(
    offer: &neomacs_display_protocol::SelectionOfferData,
    requested: &dyn winit::data_transfer::TransferType,
) -> Option<std::sync::Arc<[u8]>> {
    use crate::clipboard::wayland_selection::target_type_hint;
    use neomacs_display_protocol::{SelectionData, SelectionTarget};
    use winit::data_transfer::TypeHint;

    let requested_name = requested
        .cast_ref::<winit::platform::wayland::MimeType>()
        .map(|mime| mime.to_string());
    if let Some(requested_name) = requested_name.as_deref()
        && let Ok(target) = SelectionTarget::new(requested_name)
        && let Some(entry) = offer.entry_for(&target)
        && let SelectionData::Bytes(bytes) = entry.data()
    {
        return Some(bytes.clone().into_arc());
    }
    let hint = requested.hint()?;
    if hint == TypeHint::Plaintext {
        let wants_utf8 = matches!(
            requested_name.as_deref(),
            None | Some("UTF8_STRING" | "text/plain;charset=utf-8")
        );
        let wants_plain = requested_name.as_deref() == Some("text/plain");
        if !wants_utf8 && !wants_plain {
            return None;
        }
        if let Some(text) = offer.decoded_text() {
            if wants_plain && !text.is_ascii() {
                return None;
            }
            return Some(std::sync::Arc::from(text.as_bytes()));
        }
        if wants_utf8 {
            return offer.entries().iter().find_map(|entry| {
                let utf8_wire = entry.effective_wire_type().is_ok_and(|wire| {
                    matches!(wire.as_str(), "UTF8_STRING" | "text/plain;charset=utf-8")
                });
                match entry.data() {
                    SelectionData::Bytes(bytes) if utf8_wire => Some(bytes.clone().into_arc()),
                    _ => None,
                }
            });
        }
        return None;
    }
    offer.entries().iter().find_map(|entry| {
        if target_type_hint(entry.advertised().as_str()) != Some(hint) {
            return None;
        }
        match entry.data() {
            SelectionData::Bytes(bytes) => Some(bytes.clone().into_arc()),
            _ => None,
        }
    })
}

fn build_wayland_send_data(
    payload: crate::clipboard::wayland_selection::LiveSelectionPayload,
    current_generation: crate::clipboard::wayland_selection::LiveSelectionGeneration,
    selection: ClipboardSelection,
    refresh: crate::clipboard::SelectionRefreshClient,
) -> Box<dyn winit::data_transfer::DataTransferSend> {
    let snapshot = payload.snapshot();
    let mimes = crate::clipboard::wayland_selection::native_registration_targets(&snapshot)
        .into_iter()
        .filter_map(|target| winit::platform::wayland::MimeType::new(target.as_str()).ok())
        .collect();
    Box::new(WaylandSendData {
        payload,
        current_generation,
        mimes,
        selection,
        refresh,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::wayland_selection::{LiveOwnership, WaylandSelectionState, WaylandSlot};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn exact_mime_registration_serves_custom_targets_and_has_no_retained_history() {
        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = neomacs_display_protocol::frame_time::observe_platform_now().into_instant();
        let text = Arc::new(neomacs_display_protocol::SelectionOfferData::text("old").unwrap());
        let p1 = match state.prepare_store(
            WaylandSlot::Clipboard,
            text.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            crate::clipboard::wayland_selection::StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            text,
            p1.clone(),
            LiveOwnership::NotOwned,
            t0,
        );

        let png_offer = Arc::new(
            neomacs_display_protocol::SelectionOfferData::new(vec![
                neomacs_display_protocol::SelectionOfferEntry::new(
                    neomacs_display_protocol::SelectionTarget::new("image/png").unwrap(),
                    None,
                    neomacs_display_protocol::SelectionData::Bytes(
                        neomacs_display_protocol::SelectionBytes::new(&b"\x89PNG"[..]),
                    ),
                ),
            ])
            .unwrap(),
        );
        let p2 = match state.prepare_store(
            WaylandSlot::Clipboard,
            png_offer,
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(1),
        ) {
            crate::clipboard::wayland_selection::StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected fresh source AnnounceNow, got {other:?}"),
        };

        // The old source's payload still serves the old value; the new source
        // serves only its exact target and does not inherit old text targets.
        let old_send = build_wayland_send_data(
            p1,
            Default::default(),
            ClipboardSelection::Clipboard,
            Default::default(),
        );
        let utf8_mime = winit::platform::wayland::MimeType::new("UTF8_STRING").expect("valid MIME");
        let Some(winit::data_transfer::SendData::SharedBytes(old)) =
            old_send.data_for_type(&utf8_mime)
        else {
            panic!("old source must still serve its own text payload");
        };
        assert_eq!(old.as_ref(), b"old");

        let new_send = build_wayland_send_data(
            p2,
            Default::default(),
            ClipboardSelection::Clipboard,
            Default::default(),
        );
        assert!(new_send.has_type(&winit::data_transfer::TypeHint::Image {
            extension_hint: Some("png"),
        }));
        assert!(!new_send.has_type(&winit::data_transfer::TypeHint::Plaintext));
        assert!(new_send.data_for_type(&utf8_mime).is_none());
        let png_mime = winit::platform::wayland::MimeType::new("image/png").expect("valid MIME");
        let Some(winit::data_transfer::SendData::SharedBytes(new_png)) =
            new_send.data_for_type(&png_mime)
        else {
            panic!("current png bytes must serve the new exact target");
        };
        assert_eq!(new_png.as_ref(), b"\x89PNG");

        let custom_offer = neomacs_display_protocol::SelectionOfferData::new(vec![
            neomacs_display_protocol::SelectionOfferEntry::new(
                neomacs_display_protocol::SelectionTarget::new("application/x-neomacs-selection")
                    .unwrap(),
                None,
                neomacs_display_protocol::SelectionData::Bytes(
                    neomacs_display_protocol::SelectionBytes::new(&b"{custom}"[..]),
                ),
            ),
        ])
        .unwrap();
        let custom_send = super::build_wayland_send_data(
            crate::clipboard::wayland_selection::LiveSelectionPayload::new(Arc::new(custom_offer)),
            Default::default(),
            ClipboardSelection::Clipboard,
            Default::default(),
        );
        let advertised: Vec<String> = custom_send
            .available_types()
            .into_iter()
            .filter_map(|kind| {
                kind.cast_ref::<winit::platform::wayland::MimeType>()
                    .map(|mime| mime.to_string())
            })
            .collect();
        assert_eq!(advertised, vec!["application/x-neomacs-selection"]);
        let custom_mime =
            winit::platform::wayland::MimeType::new("application/x-neomacs-selection")
                .expect("valid custom MIME");
        let Some(winit::data_transfer::SendData::SharedBytes(custom)) =
            custom_send.data_for_type(&custom_mime)
        else {
            panic!("custom MIME target must be served verbatim");
        };
        assert_eq!(custom.as_ref(), b"{custom}");

        // Non-byte typed data stays available locally but is not advertised
        // as a peer-servable MIME type.
        let typed = neomacs_display_protocol::SelectionOfferData::new(vec![
            neomacs_display_protocol::SelectionOfferEntry::new(
                neomacs_display_protocol::SelectionTarget::new("image/png").unwrap(),
                None,
                neomacs_display_protocol::SelectionData::Int16(7),
            ),
        ])
        .unwrap();
        let typed_send = super::build_wayland_send_data(
            crate::clipboard::wayland_selection::LiveSelectionPayload::new(Arc::new(typed)),
            Default::default(),
            ClipboardSelection::Clipboard,
            Default::default(),
        );
        let png_hint = winit::data_transfer::TypeHint::Image {
            extension_hint: Some("png"),
        };
        assert!(!typed_send.has_type(&png_hint));
        assert!(typed_send.data_for_type(&png_hint).is_none());

        let latin1 = neomacs_display_protocol::SelectionOfferData::new(vec![
            neomacs_display_protocol::SelectionOfferEntry::new(
                neomacs_display_protocol::SelectionTarget::new("STRING").unwrap(),
                None,
                neomacs_display_protocol::SelectionData::Bytes(
                    neomacs_display_protocol::SelectionBytes::new(&[0xe9][..]),
                ),
            ),
        ])
        .unwrap();
        let latin1_send = super::build_wayland_send_data(
            crate::clipboard::wayland_selection::LiveSelectionPayload::new(Arc::new(latin1)),
            Default::default(),
            ClipboardSelection::Clipboard,
            Default::default(),
        );
        let plain = winit::data_transfer::TypeHint::Plaintext;
        assert!(!latin1_send.has_type(&plain));
        assert!(latin1_send.data_for_type(&plain).is_none());

        let utf8 = neomacs_display_protocol::SelectionOfferData::new_with_decoded_text(
            vec![neomacs_display_protocol::SelectionOfferEntry::new(
                neomacs_display_protocol::SelectionTarget::new("STRING").unwrap(),
                None,
                neomacs_display_protocol::SelectionData::Bytes(
                    neomacs_display_protocol::SelectionBytes::new(&[0xe9][..]),
                ),
            )],
            Some("\u{e9}".to_owned()),
        )
        .unwrap();
        let utf8_send = super::build_wayland_send_data(
            crate::clipboard::wayland_selection::LiveSelectionPayload::new(Arc::new(utf8)),
            Default::default(),
            ClipboardSelection::Clipboard,
            Default::default(),
        );
        let plain_mime = winit::platform::wayland::MimeType::new("text/plain").expect("valid MIME");
        let charset_mime = winit::platform::wayland::MimeType::new("text/plain;charset=utf-8")
            .expect("valid MIME");
        assert!(utf8_send.has_type(&plain));
        assert!(utf8_send.has_type(&utf8_mime));
        assert!(utf8_send.has_type(&charset_mime));
        assert!(
            !utf8_send.has_type(&plain_mime),
            "non-ASCII decoded text cannot serve bare text/plain"
        );
        assert!(utf8_send.data_for_type(&plain_mime).is_none());
        for requested in [&utf8_mime, &charset_mime] {
            let Some(winit::data_transfer::SendData::SharedBytes(bytes)) =
                utf8_send.data_for_type(requested)
            else {
                panic!("UTF-8 alias must be generated from decoded producer text");
            };
            assert_eq!(bytes.as_ref(), "\u{e9}".as_bytes());
        }
    }

    #[test]
    fn compatible_mime_aliases_serve_family_bytes_and_keep_exact_entries() {
        let jpeg = Arc::new(
            neomacs_display_protocol::SelectionOfferData::new(vec![
                neomacs_display_protocol::SelectionOfferEntry::new(
                    neomacs_display_protocol::SelectionTarget::new("image/pjpeg").unwrap(),
                    None,
                    neomacs_display_protocol::SelectionData::Bytes(
                        neomacs_display_protocol::SelectionBytes::new(&b"jpg"[..]),
                    ),
                ),
            ])
            .unwrap(),
        );
        let jpeg_send = super::build_wayland_send_data(
            crate::clipboard::wayland_selection::LiveSelectionPayload::new(jpeg),
            Default::default(),
            ClipboardSelection::Clipboard,
            Default::default(),
        );
        let alias_mime = winit::platform::wayland::MimeType::new("image/jpeg").expect("valid MIME");
        assert!(jpeg_send.has_type(&alias_mime));
        let Some(winit::data_transfer::SendData::SharedBytes(bytes)) =
            jpeg_send.data_for_type(&alias_mime)
        else {
            panic!("image/jpeg alias must serve pjpeg bytes");
        };
        assert_eq!(bytes.as_ref(), b"jpg");

        let wav = Arc::new(
            neomacs_display_protocol::SelectionOfferData::new(vec![
                neomacs_display_protocol::SelectionOfferEntry::new(
                    neomacs_display_protocol::SelectionTarget::new("audio/x-wav").unwrap(),
                    None,
                    neomacs_display_protocol::SelectionData::Bytes(
                        neomacs_display_protocol::SelectionBytes::new(&b"wav"[..]),
                    ),
                ),
            ])
            .unwrap(),
        );
        let wav_send = super::build_wayland_send_data(
            crate::clipboard::wayland_selection::LiveSelectionPayload::new(wav),
            Default::default(),
            ClipboardSelection::Clipboard,
            Default::default(),
        );
        let wav_alias = winit::platform::wayland::MimeType::new("audio/wav").expect("valid MIME");
        assert!(wav_send.has_type(&wav_alias));
        let Some(winit::data_transfer::SendData::SharedBytes(bytes)) =
            wav_send.data_for_type(&wav_alias)
        else {
            panic!("audio/wav alias must serve x-wav bytes");
        };
        assert_eq!(bytes.as_ref(), b"wav");

        let explicit = Arc::new(
            neomacs_display_protocol::SelectionOfferData::new(vec![
                neomacs_display_protocol::SelectionOfferEntry::new(
                    neomacs_display_protocol::SelectionTarget::new("image/jpeg").unwrap(),
                    None,
                    neomacs_display_protocol::SelectionData::Bytes(
                        neomacs_display_protocol::SelectionBytes::new(&b"jpeg"[..]),
                    ),
                ),
                neomacs_display_protocol::SelectionOfferEntry::new(
                    neomacs_display_protocol::SelectionTarget::new("image/pjpeg").unwrap(),
                    None,
                    neomacs_display_protocol::SelectionData::Bytes(
                        neomacs_display_protocol::SelectionBytes::new(&b"pjpeg"[..]),
                    ),
                ),
            ])
            .unwrap(),
        );
        let explicit_send = super::build_wayland_send_data(
            crate::clipboard::wayland_selection::LiveSelectionPayload::new(explicit),
            Default::default(),
            ClipboardSelection::Clipboard,
            Default::default(),
        );
        let a = winit::platform::wayland::MimeType::new("image/jpeg").expect("valid MIME");
        let b = winit::platform::wayland::MimeType::new("image/pjpeg").expect("valid MIME");
        let Some(winit::data_transfer::SendData::SharedBytes(a_bytes)) =
            explicit_send.data_for_type(&a)
        else {
            panic!("exact image/jpeg must serve its own bytes");
        };
        let Some(winit::data_transfer::SendData::SharedBytes(b_bytes)) =
            explicit_send.data_for_type(&b)
        else {
            panic!("exact image/pjpeg must serve its own bytes");
        };
        assert_eq!(a_bytes.as_ref(), b"jpeg");
        assert_eq!(b_bytes.as_ref(), b"pjpeg");
    }

    #[test]
    fn failed_dynamic_refresh_declines_without_retained_fallback() {
        use crate::clipboard::wayland_selection::LiveSelectionPayload;
        let stale = Arc::new(
            neomacs_display_protocol::SelectionOfferData::text("stale")
                .unwrap()
                .with_request_time(true),
        );
        let send = build_wayland_send_data(
            LiveSelectionPayload::new(stale),
            Default::default(),
            ClipboardSelection::Clipboard,
            crate::clipboard::SelectionRefreshClient::default(),
        );
        let utf8_mime = winit::platform::wayland::MimeType::new("UTF8_STRING").expect("valid MIME");
        assert!(
            send.data_for_type(&utf8_mime).is_none(),
            "a failed refresh must decline instead of serving a stale snapshot"
        );
    }

    #[test]
    fn surviving_dynamic_source_refreshes_latest_generation_after_rejected_replacement() {
        use crate::clipboard::wayland_selection::SlotEvent;
        use neomacs_display_protocol::{
            SelectionBytes, SelectionData, SelectionGeneration, SelectionOfferData,
            SelectionOfferEntry, SelectionTarget,
        };

        let mut state = WaylandSelectionState::<u64>::default();
        let t0 = neomacs_display_protocol::frame_time::observe_platform_now().into_instant();

        let g1 = SelectionGeneration::new(1);
        let g2 = SelectionGeneration::new(2);
        let offer_a = Arc::new(
            SelectionOfferData::text("initial-a")
                .unwrap()
                .with_request_time(true)
                .with_generation(g1),
        );
        let payload_a = match state.prepare_store(
            WaylandSlot::Clipboard,
            offer_a.clone(),
            LiveOwnership::NotOwned,
            t0,
        ) {
            crate::clipboard::wayland_selection::StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow for A, got {other:?}"),
        };
        let (input_tx, input_rx) = crossbeam_channel::unbounded();
        let refresh = crate::clipboard::SelectionRefreshClient::new(input_tx);
        let send_a = build_wayland_send_data(
            payload_a.clone(),
            state.live_generation(WaylandSlot::Clipboard),
            ClipboardSelection::Clipboard,
            refresh,
        );
        state.commit_announced(
            WaylandSlot::Clipboard,
            1,
            offer_a,
            payload_a,
            LiveOwnership::NotOwned,
            t0,
        );
        state.process_event(WaylandSlot::Clipboard, SlotEvent::Accepted(1));

        // Dynamic replacement B adds image/png alongside UTF-8 at generation g2.
        let offer_b = Arc::new(
            SelectionOfferData::new_with_decoded_text(
                vec![
                    SelectionOfferEntry::new(
                        SelectionTarget::new("UTF8_STRING").unwrap(),
                        None,
                        SelectionData::Bytes(SelectionBytes::new(&b"initial-b"[..])),
                    ),
                    SelectionOfferEntry::new(
                        SelectionTarget::new("image/png").unwrap(),
                        None,
                        SelectionData::Bytes(SelectionBytes::new(&b"\x89PNG"[..])),
                    ),
                ],
                Some("initial-b".to_owned()),
            )
            .unwrap()
            .with_request_time(true)
            .with_generation(g2),
        );
        let payload_b = match state.prepare_store(
            WaylandSlot::Clipboard,
            offer_b.clone(),
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(1),
        ) {
            crate::clipboard::wayland_selection::StorePlan::AnnounceNow { payload } => payload,
            other => panic!("expected AnnounceNow for B, got {other:?}"),
        };
        state.commit_announced(
            WaylandSlot::Clipboard,
            2,
            offer_b,
            payload_b,
            LiveOwnership::Owned(1),
            t0 + Duration::from_millis(1),
        );
        // Compositor rejects B; source A remains live while Lisp holds g2.
        state.process_event(
            WaylandSlot::Clipboard,
            SlotEvent::Rejected {
                token: 2,
                surviving: Some(1),
            },
        );

        let evaluator = std::thread::spawn(move || {
            let mut active = Some((
                g2,
                Arc::new(
                    SelectionOfferData::text("live-b")
                        .unwrap()
                        .with_request_time(true)
                        .with_generation(g2),
                ),
            ));
            while let Ok(event) = input_rx.recv() {
                if let crate::thread_comm::InputEvent::SelectionRefreshRequest {
                    generation,
                    reply,
                    ..
                } = event
                {
                    let answer = active.as_ref().and_then(|(current_gen, offer)| {
                        (*current_gen == generation).then(|| Arc::clone(offer))
                    });
                    let _ = reply.send(answer);
                    // After serving once, simulate Lisp disowning the selection.
                    active = None;
                }
            }
        });

        let utf8_mime = winit::platform::wayland::MimeType::new("UTF8_STRING").expect("valid MIME");
        let Some(winit::data_transfer::SendData::SharedBytes(bytes)) =
            send_a.data_for_type(&utf8_mime)
        else {
            panic!("surviving dynamic source A must refresh current generation g2");
        };
        assert_eq!(bytes.as_ref(), b"live-b");

        // Once cleared/disowned in Lisp, subsequent refresh declines.
        state.clear(WaylandSlot::Clipboard);
        assert!(
            send_a.data_for_type(&utf8_mime).is_none(),
            "after disown, dynamic source must decline instead of serving stale bytes"
        );
        drop(send_a);
        evaluator.join().expect("mock evaluator thread");
    }
}
