//! CLIPBOARD reads through the `ext-data-control-v1` protocol.
//!
//! Winit owns the only per-seat `wl_data_device`, so the native read path is
//! the offer it snapshots on the focused seat.  That device cannot observe a
//! selection without seat focus (#889), and some compositors route offers only
//! to the first device a client created.  Hyprland is one: with Winit's device
//! first, a second device would never receive an offer even while Neomacs has
//! keyboard focus.
//!
//! A data-control device is not a `wl_data_device` and is not tied to
//! keyboard focus, so it observes the selection regardless of how the
//! compositor routes data-device offers.  The reader is used only when the
//! Winit offer is absent or retired; it creates one short-lived device per
//! read, takes the selection the compositor sends on creation, transfers it
//! and destroys every object it was given.

use super::text_policy::TextMime;
use neomacs_display_protocol::{
    ForeignSelectionEncoding, MAX_SELECTION_BYTES, SelectionAbsence, SelectionBytes, SelectionData,
    SelectionError, SelectionOperation, SelectionReply, SelectionRequest, SelectionTarget,
    SelectionValue, TargetList,
};

use std::ffi::c_void;
use std::io::{ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd};
use std::ptr::NonNull;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_backend::client::{Backend, WaylandError};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
};

/// Upper bound for one transfer.  It stays below the GUI host's reply wait so
/// a stalled selection owner fails this read instead of the next request.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Default)]
struct ReaderState {
    /// Globals advertised during the initial registry handshake.
    globals: Vec<(u32, String, u32)>,
    /// Every offer introduced while the per-read device existed.
    offers: Vec<ext_data_control_offer_v1::ExtDataControlOfferV1>,
    selection: Option<ext_data_control_offer_v1::ExtDataControlOfferV1>,
    /// The per-request sync completed, so the creation-time selection event
    /// has already been delivered.
    sync_done: bool,
}

impl Dispatch<WlCallback, ()> for ReaderState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: <WlCallback as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.sync_done = true;
        }
    }
}

#[derive(Default)]
struct OfferMimes(Mutex<Vec<String>>);

impl Dispatch<wl_registry::WlRegistry, ()> for ReaderState {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        }
    }
}

delegate_noop!(ReaderState: ignore wl_seat::WlSeat);
delegate_noop!(ReaderState: ignore ext_data_control_manager_v1::ExtDataControlManagerV1);

impl Dispatch<ext_data_control_device_v1::ExtDataControlDeviceV1, ()> for ReaderState {
    fn event(
        state: &mut Self,
        _: &ext_data_control_device_v1::ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => state.offers.push(id),
            ext_data_control_device_v1::Event::Selection { id } => state.selection = id,
            // PRIMARY offers are collected in `offers` and destroyed with
            // them; `finished` leaves no selection, which reads as empty.
            _ => {}
        }
    }

    event_created_child!(ReaderState, ext_data_control_device_v1::ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE =>
            (ext_data_control_offer_v1::ExtDataControlOfferV1, OfferMimes::default()),
    ]);
}

impl Dispatch<ext_data_control_offer_v1::ExtDataControlOfferV1, OfferMimes> for ReaderState {
    fn event(
        _: &mut Self,
        _: &ext_data_control_offer_v1::ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        mimes: &OfferMimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            mimes
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(mime_type);
        }
    }
}

/// Wayland primary-selection manager interface Winit binds for native PRIMARY
/// (`smithay-client-toolkit::primary_selection::PrimarySelectionManagerState`).
///
/// Production routing asks Winit's `selection_supported`; this predicate
/// documents and tests which compositors advertise the protocol.
#[cfg(test)]
pub(super) const PRIMARY_SELECTION_MANAGER_INTERFACE: &str =
    "zwp_primary_selection_device_manager_v1";

/// Pure registry-global predicate for primary-selection support.
#[cfg(test)]
pub(super) fn globals_advertise_primary_selection<'a>(
    interfaces: impl IntoIterator<Item = &'a str>,
) -> bool {
    interfaces
        .into_iter()
        .any(|interface| interface == PRIMARY_SELECTION_MANAGER_INTERFACE)
}

/// A private event queue on the shared display, bound to data-control.
///
/// One request is active at a time. `begin` queues the device creation and a
/// `wl_display.sync`; the worker's poll loop then includes the connection and
/// transfer fds and calls `advance` on readiness. Nothing here blocks: the
/// registry handshake happens once, on the thread that constructs the reader,
/// and every per-request step is a callback or a non-blocking pipe read.
pub(super) struct DataControlReader {
    connection: Connection,
    /// A clone of the connection's backend, kept so `poll_fd` can borrow it.
    backend: Backend,
    queue: EventQueue<ReaderState>,
    state: ReaderState,
    manager: ext_data_control_manager_v1::ExtDataControlManagerV1,
    seat: wl_seat::WlSeat,
    request: Option<DcRequest>,
}

struct DcRequest {
    device: ext_data_control_device_v1::ExtDataControlDeviceV1,
    /// Done callback of the sync queued after the device was created, so the
    /// selection event the compositor sends on creation is already delivered.
    _sync: WlCallback,
    request: SelectionRequest,
    deadline: Instant,
    phase: DcPhase,
}

enum DcPhase {
    AwaitingSelection,
    Transfer {
        encoding: ForeignSelectionEncoding,
        reader: std::io::PipeReader,
        bytes: Vec<u8>,
        last_progress: Instant,
    },
}

enum DcMimeChoice {
    Transfer {
        mime: String,
        encoding: ForeignSelectionEncoding,
    },
    Missing,
}

fn is_text_fallback_target(target: &SelectionTarget) -> bool {
    matches!(
        target.known(),
        Some(
            neomacs_display_protocol::KnownTarget::String
                | neomacs_display_protocol::KnownTarget::Utf8String
                | neomacs_display_protocol::KnownTarget::Text
                | neomacs_display_protocol::KnownTarget::TextPlain
                | neomacs_display_protocol::KnownTarget::TextPlainUtf8
        )
    )
}

/// GNU-ordered, duplicate-free target list from an offer's MIME strings,
/// hiding Winit's private ownership marker.
fn offer_targets(mimes: &[String]) -> TargetList {
    TargetList::new(
        mimes
            .iter()
            .filter(|mime| !mime.starts_with("application/x-neomacs-selection-owner-"))
            .filter_map(|mime| SelectionTarget::new(mime).ok()),
    )
}

fn choose_mime_for_request(mimes: &[String], target: &SelectionTarget) -> DcMimeChoice {
    if mimes.iter().any(|mime| mime == target.as_str()) {
        return DcMimeChoice::Transfer {
            mime: target.as_str().to_owned(),
            encoding: ForeignSelectionEncoding::from_wire_type(target.as_str()),
        };
    }
    if is_text_fallback_target(target) {
        if let Some(mime) = TextMime::choose(mimes) {
            return DcMimeChoice::Transfer {
                mime: mime.as_str().to_owned(),
                encoding: mime.encoding(),
            };
        }
    }
    DcMimeChoice::Missing
}

/// Maximum bytes drained from one transfer pipe before returning control to
/// the event loop so deadlines and other requests cannot be starved.
const TRANSFER_READ_BUDGET_BYTES: usize = 256 * 1024;

/// Drain at most `budget` bytes from a non-blocking transfer pipe into
/// `bytes`. Returns the completed bytes on EOF, `None` when the budget or
/// `WouldBlock` stopped this turn, or a typed error on overflow/read failure.
fn drain_transfer_available(
    reader: &mut std::io::PipeReader,
    bytes: &mut Vec<u8>,
    last_progress: &mut Instant,
    now: Instant,
    limit: usize,
    mut budget: usize,
) -> Result<Option<Vec<u8>>, SelectionError> {
    let mut chunk = [0_u8; 8192];
    loop {
        if budget == 0 {
            return Ok(None);
        }
        let want = budget.min(chunk.len());
        match reader.read(&mut chunk[..want]) {
            Ok(0) => return Ok(Some(std::mem::take(bytes))),
            Ok(n) => {
                if bytes.len().saturating_add(n) > limit {
                    return Err(SelectionError::TooLarge { limit });
                }
                bytes.extend_from_slice(&chunk[..n]);
                budget = budget.saturating_sub(n);
                *last_progress = now;
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => return Ok(None),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(data_control_error(format!("data-control read: {err}"))),
        }
    }
}

fn data_control_error(detail: impl std::fmt::Display) -> SelectionError {
    SelectionError::Transport {
        operation: SelectionOperation::Get,
        detail: detail.to_string(),
    }
}

/// What one `advance` call produced.
pub(super) enum DcProgress {
    Pending,
    Finished(Result<SelectionReply, SelectionError>),
}

enum DcStep {
    Pending,
    Finish(Result<SelectionReply, SelectionError>),
}

/// Outcome of the bounded registry handshake in [`DataControlReader::connect`].
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ConnectError {
    TimedOut,
    Failed(String),
}

impl DataControlReader {
    /// Bind data-control on `display` before `deadline`, or `Ok(None)` when
    /// the compositor does not offer it (or offers no seat).
    ///
    /// # Safety
    ///
    /// `display` must be a live `wl_display` that outlives the reader.
    pub(super) unsafe fn connect(
        display: NonNull<c_void>,
        deadline: Instant,
    ) -> Result<Option<Self>, ConnectError> {
        // SAFETY: guaranteed by the caller.  A foreign backend never
        // disconnects the display it borrows.
        let backend = unsafe { Backend::from_foreign_display(display.as_ptr().cast()) };
        let connection = Connection::from_backend(backend);
        Self::connect_connection(connection, deadline)
    }

    fn connect_connection(
        connection: Connection,
        deadline: Instant,
    ) -> Result<Option<Self>, ConnectError> {
        let mut queue = connection.new_event_queue::<ReaderState>();
        let handle = queue.handle();
        let mut state = ReaderState::default();
        let registry = connection.display().get_registry(&handle, ());
        let _sync = connection.display().sync(&handle, ());
        match connection.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => {}
            Err(err) => {
                return Err(ConnectError::Failed(format!(
                    "data-control registry flush: {err}"
                )));
            }
        }
        while !state.sync_done {
            queue.dispatch_pending(&mut state).map_err(|err| {
                ConnectError::Failed(format!("data-control registry dispatch: {err}"))
            })?;
            if state.sync_done {
                break;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(ConnectError::TimedOut);
            };
            if let Some(guard) = queue.prepare_read() {
                let fd = guard.connection_fd();
                let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                let timeout = Timespec::try_from(remaining).unwrap_or(Timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                });
                match poll(&mut fds, Some(&timeout)) {
                    Ok(0) => return Err(ConnectError::TimedOut),
                    Ok(_) => match guard.read() {
                        Ok(_) => {}
                        Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => {}
                        Err(err) => {
                            return Err(ConnectError::Failed(format!(
                                "data-control registry read: {err}"
                            )));
                        }
                    },
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(err) => {
                        return Err(ConnectError::Failed(format!(
                            "data-control registry poll: {err}"
                        )));
                    }
                }
            }
        }

        let manager_name = state
            .globals
            .iter()
            .find(|(_, interface, version)| {
                interface == ext_data_control_manager_v1::ExtDataControlManagerV1::interface().name
                    && *version >= 1
            })
            .map(|(name, _, _)| *name);
        let Some(manager_name) = manager_name else {
            return Ok(None);
        };
        // Read the first advertised seat.  Desktop compositors expose one;
        // on a multi-seat wlroots setup this may differ from the seat Winit's
        // selection devices belong to.
        let seat_name = state
            .globals
            .iter()
            .find(|(_, interface, version)| {
                interface == wl_seat::WlSeat::interface().name && *version >= 1
            })
            .map(|(name, _, _)| *name);
        let Some(seat_name) = seat_name else {
            return Ok(None);
        };
        let manager = registry.bind::<ext_data_control_manager_v1::ExtDataControlManagerV1, _, _>(
            manager_name,
            1,
            &handle,
            (),
        );
        let seat = registry.bind::<wl_seat::WlSeat, _, _>(seat_name, 1, &handle, ());
        let backend = connection.backend();
        Ok(Some(Self {
            connection,
            backend,
            queue,
            state: ReaderState::default(),
            manager,
            seat,
            request: None,
        }))
    }

    /// The connection fd for the reader's poll set while a request is active.
    pub(super) fn connection_fd(&self) -> BorrowedFd<'_> {
        self.backend.poll_fd()
    }

    /// The transfer pipe fd, once the receive request was sent.
    pub(super) fn transfer_fd(&self) -> Option<BorrowedFd<'_>> {
        match &self.request.as_ref()?.phase {
            DcPhase::Transfer { reader, .. } => Some(reader.as_fd()),
            DcPhase::AwaitingSelection => None,
        }
    }

    pub(super) fn is_busy(&self) -> bool {
        self.request.is_some()
    }

    /// Queue one read: create a device and a sync. The compositor sends the
    /// current selection when the device is created, before the sync's done.
    /// The request deadline honors the caller's `expires_at` capped by
    /// `TRANSFER_TIMEOUT` (R4-4).
    pub(super) fn begin(
        &mut self,
        now: Instant,
        expires_at: Instant,
        request: SelectionRequest,
    ) -> Result<(), String> {
        if self.request.is_some() {
            return Err("data-control reader already has a request".to_owned());
        }
        self.state = ReaderState::default();
        let handle = self.queue.handle();
        let device = self.manager.get_data_device(&self.seat, &handle, ());
        let sync = self.connection.display().sync(&handle, ());
        match self.connection.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => {}
            Err(err) => {
                device.destroy();
                return Err(format!("data-control flush: {err}"));
            }
        }
        self.request = Some(DcRequest {
            device,
            _sync: sync,
            request,
            deadline: expires_at.min(now + TRANSFER_TIMEOUT),
            phase: DcPhase::AwaitingSelection,
        });
        Ok(())
    }

    /// Dispatch what already arrived and advance the request.
    pub(super) fn advance(&mut self, now: Instant) -> DcProgress {
        let Some(mut request) = self.request.take() else {
            return DcProgress::Finished(Err(data_control_error("data-control reader is idle")));
        };
        if now >= request.deadline {
            return self.finish(
                request,
                Err(SelectionError::TimedOut {
                    timeout_ms: TRANSFER_TIMEOUT.as_millis() as u64,
                }),
            );
        }
        if let Err(err) = self.queue.dispatch_pending(&mut self.state) {
            return self.finish(
                request,
                Err(data_control_error(format!("data-control dispatch: {err}"))),
            );
        }
        if let Some(guard) = self.queue.prepare_read() {
            let fd = guard.connection_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            let timeout = Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            if poll(&mut fds, Some(&timeout)).is_ok_and(|ready| ready > 0) {
                let _ = guard.read();
                if let Err(err) = self.queue.dispatch_pending(&mut self.state) {
                    return self.finish(
                        request,
                        Err(data_control_error(format!("data-control dispatch: {err}"))),
                    );
                }
            }
        }

        let step = match &mut request.phase {
            DcPhase::AwaitingSelection => {
                if !self.state.sync_done {
                    DcStep::Pending
                } else if let Some(offer) = self.state.selection.clone() {
                    let mimes = offer
                        .data::<OfferMimes>()
                        .map(|mimes| {
                            mimes
                                .0
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .clone()
                        })
                        .unwrap_or_default();
                    match &request.request {
                        SelectionRequest::Targets => {
                            DcStep::Finish(Ok(SelectionReply::Targets(offer_targets(&mimes))))
                        }
                        SelectionRequest::Timestamp => DcStep::Finish(Ok(SelectionReply::Absent(
                            SelectionAbsence::TargetUnavailable,
                        ))),
                        SelectionRequest::Target(target) => {
                            match choose_mime_for_request(&mimes, target) {
                                DcMimeChoice::Missing => DcStep::Finish(Ok(
                                    SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
                                )),
                                DcMimeChoice::Transfer { mime, encoding } => {
                                    match self.start_transfer(&offer, mime, encoding, now) {
                                        Ok(phase) => {
                                            request.phase = phase;
                                            DcStep::Pending
                                        }
                                        Err(err) => DcStep::Finish(Err(data_control_error(err))),
                                    }
                                }
                            }
                        }
                    }
                } else {
                    DcStep::Finish(Ok(SelectionReply::Absent(SelectionAbsence::NoSelection)))
                }
            }
            DcPhase::Transfer {
                encoding,
                reader,
                bytes,
                last_progress,
            } => {
                if now.saturating_duration_since(*last_progress) >= TRANSFER_TIMEOUT {
                    DcStep::Finish(Err(SelectionError::TimedOut {
                        timeout_ms: TRANSFER_TIMEOUT.as_millis() as u64,
                    }))
                } else {
                    match drain_transfer_available(
                        reader,
                        bytes,
                        last_progress,
                        now,
                        MAX_SELECTION_BYTES,
                        TRANSFER_READ_BUDGET_BYTES,
                    ) {
                        Ok(Some(bytes)) => {
                            let value = SelectionValue::Foreign {
                                data: SelectionData::Bytes(SelectionBytes::from_vec(bytes)),
                                encoding: *encoding,
                            };
                            DcStep::Finish(Ok(SelectionReply::Data(value)))
                        }
                        Ok(None) => DcStep::Pending,
                        Err(err) => DcStep::Finish(Err(err)),
                    }
                }
            }
        };

        match step {
            DcStep::Pending => {
                self.request = Some(request);
                DcProgress::Pending
            }
            DcStep::Finish(result) => self.finish(request, result),
        }
    }

    fn start_transfer(
        &mut self,
        offer: &ext_data_control_offer_v1::ExtDataControlOfferV1,
        mime: String,
        encoding: ForeignSelectionEncoding,
        now: Instant,
    ) -> Result<DcPhase, String> {
        let (reader, writer) =
            std::io::pipe().map_err(|err| format!("data-control pipe: {err}"))?;
        Self::set_non_blocking(reader.as_fd())?;
        offer.receive(mime.clone(), writer.as_fd());
        // Only the selection owner may hold the write end, or EOF never comes.
        drop(writer);
        match self.connection.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => {}
            Err(err) => return Err(format!("data-control flush: {err}")),
        }
        Ok(DcPhase::Transfer {
            encoding,
            reader,
            bytes: Vec::new(),
            last_progress: now,
        })
    }

    fn set_non_blocking(fd: BorrowedFd<'_>) -> Result<(), String> {
        let flags = rustix::fs::fcntl_getfl(fd).map_err(|err| err.to_string())?;
        rustix::fs::fcntl_setfl(fd, flags | rustix::fs::OFlags::NONBLOCK)
            .map_err(|err| err.to_string())
    }

    fn finish(
        &mut self,
        request: DcRequest,
        result: Result<SelectionReply, SelectionError>,
    ) -> DcProgress {
        for offer in self.state.offers.drain(..) {
            offer.destroy();
        }
        // `selection` is one of the offers; destroy each object once.
        self.state.selection = None;
        self.state.sync_done = false;
        request.device.destroy();
        let _ = self.connection.flush();
        DcProgress::Finished(result)
    }
}

impl Drop for DataControlReader {
    fn drop(&mut self) {
        self.manager.destroy();
        let _ = self.connection.flush();
    }
}

/// Synchronous pipe read used by the transfer-mechanics unit tests.
#[cfg(test)]
fn read_to_end_before(
    reader: &mut std::io::PipeReader,
    deadline: Instant,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("data-control transfer timed out".to_owned());
        }
        let timeout = Timespec::try_from(remaining).map_err(|err| err.to_string())?;
        let mut fds = [PollFd::new(reader, PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => return Err(format!("data-control poll: {err}")),
        }
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(bytes),
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(format!("data-control read: {err}")),
        }
    }
}
#[cfg(test)]
#[path = "tests/wayland_data_control_test.rs"]
mod tests;
