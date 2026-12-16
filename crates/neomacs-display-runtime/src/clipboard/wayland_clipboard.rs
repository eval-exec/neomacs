//! Foreign Wayland selection pipe reader.
//!
//! Winit owns the only per-seat selection devices for both
//! `Selection::Clipboard` and `Selection::Primary`. This worker owns no
//! Winit selection object and no event queue of its own; it starts one
//! transfer on a [`SelectionOffer`] that the display thread snapshotted and
//! pumps the pipe non-blockingly. When CLIPBOARD has no observable offer it
//! falls back to the data-control protocol, driven as one more pollable source
//! with a deadline, so no request blocks this thread.

use super::text_policy::{self, TextMime, TextRead};
use crate::thread_comm::ClipboardSelection;
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use neomacs_display_protocol::{
    ForeignSelectionEncoding, KnownTarget, SelectionAbsence, SelectionBytes, SelectionData,
    SelectionError, SelectionOperation, SelectionReply, SelectionRequest, SelectionTarget,
    SelectionValue, TargetList,
};
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::collections::VecDeque;
use std::io::{ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use winit::event_loop::OwnedDisplayHandle;
use winit::platform::wayland::{SelectionOffer, SelectionReceiveError};

use super::wayland_data_control::{ConnectError, DataControlReader, DcProgress};

/// Inactivity timeout for a selection transfer (reset whenever bytes flow) and
/// hard wall-clock cap slightly under the Lisp side's 5 s reply timeout.
const TRANSFER_IDLE_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_TRANSFER_DURATION: Duration = Duration::from_millis(4_500);

/// Maximum bytes drained from one read pipe per turn so a streaming owner
/// cannot starve command handling.
const MAX_PUMP_BYTES_PER_TURN: usize = 256 * 1024;

/// Hard size cap on one incoming foreign selection (64 MiB).
const MAX_SELECTION_BYTES: usize = 64 * 1024 * 1024;

/// Wakeup byte written to the worker's self-pipe when a command is queued.
const WAKE_BYTE: [u8; 1] = [1];

/// Bounded wait for a reader shutdown before detaching it.
const WORKER_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);

/// How often the loop wakes while a data-control request or connect is live.
const DATA_CONTROL_TICK: Duration = Duration::from_millis(100);

/// One request to read a selection the display thread could not serve by an
/// offer. The worker replies with the evaluator-facing value or absence.
pub(super) enum ReadCommand {
    Read {
        selection: ClipboardSelection,
        offer: Option<SelectionOffer>,
        request: SelectionRequest,
        expires_at: Instant,
        reply: Sender<Result<SelectionReply, SelectionError>>,
    },
    Exit,
}

struct ReadTransfer {
    reader: PipeReader,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "retained for transfer diagnostics")
    )]
    mime: String,
    encoding: ForeignSelectionEncoding,
    bytes: Vec<u8>,
    idle_deadline: Instant,
    hard_deadline: Instant,
    reply: Option<Sender<Result<SelectionReply, SelectionError>>>,
}

impl ReadTransfer {
    fn effective_deadline(&self) -> Instant {
        self.idle_deadline.min(self.hard_deadline)
    }
}

enum PumpStep {
    Pending,
    Done(PumpOutcome),
}

enum PumpOutcome {
    Complete(Vec<u8>),
    Error(String),
}

/// A CLIPBOARD absence waiting for the data-control fallback.
struct FallbackRequest {
    absence: TextRead,
    expires_at: Instant,
    reply: Sender<Result<SelectionReply, SelectionError>>,
}

enum DataControl {
    Unbound,
    /// The one-time registry handshake is running with a bounded poll
    /// deadline so the connector thread always exits and can be reaped.
    Connecting {
        receiver: Receiver<Result<Option<DataControlReader>, ConnectError>>,
        handle: JoinHandle<()>,
        deadline: Instant,
        backoff: Duration,
    },
    /// A previous connect attempt timed out; wait until `retry_at` before
    /// spawning another attempt instead of disabling data-control permanently
    /// for the rest of the session (R4-4).
    RetryAfter {
        retry_at: Instant,
        backoff: Duration,
    },
    Unavailable,
    Bound(DataControlReader),
}

/// Upper bound on one data-control registry handshake, plus exponential
/// backoff bounds for retrying after a connect timeout (R4-4).
const DATA_CONTROL_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const DATA_CONTROL_RETRY_INITIAL: Duration = Duration::from_secs(2);
const DATA_CONTROL_RETRY_MAX: Duration = Duration::from_secs(30);

fn next_retry_backoff(previous: Duration) -> Duration {
    if previous.is_zero() {
        DATA_CONTROL_RETRY_INITIAL
    } else {
        previous.saturating_mul(2).min(DATA_CONTROL_RETRY_MAX)
    }
}

struct ReaderState {
    /// Bound reader before the display handle: the reader's connection borrows
    /// the display and must be dropped first.
    data_control: DataControl,
    active_reads: Vec<ReadTransfer>,
    active_fallback: Option<FallbackRequest>,
    deferred_fallbacks: VecDeque<FallbackRequest>,
    /// Connector threads whose deadline elapsed and are exiting; reaped once
    /// finished so retries never accumulate leaked threads.
    exiting_connectors: Vec<JoinHandle<()>>,
    /// Shared with the one-shot connector thread so the display outlives any
    /// connection still being built.
    display: Arc<OwnedDisplayHandle>,
}

fn is_text_mime_fallback_target(target: &SelectionTarget) -> bool {
    matches!(
        target.known(),
        Some(
            KnownTarget::String
                | KnownTarget::Utf8String
                | KnownTarget::Text
                | KnownTarget::TextPlain
                | KnownTarget::TextPlainUtf8
        )
    )
}

/// Winit prepends this internal marker to our outgoing sources to detect
/// accepted stores; it is transport bookkeeping, never a public data format.
const WINIT_SELECTION_MARKER_PREFIX: &str = "application/x-neomacs-selection-owner-";

fn is_internal_wayland_marker(mime: &str) -> bool {
    mime.starts_with(WINIT_SELECTION_MARKER_PREFIX)
}

/// Convert an offer's MIME list to GNU's ordered, duplicate-free TARGETS
/// symbol vector. Names that are not valid atoms are skipped, never fatal.
fn offer_target_list(mimes: &[String]) -> TargetList {
    TargetList::new(
        mimes
            .iter()
            .filter(|mime| !is_internal_wayland_marker(mime))
            .filter_map(|mime| SelectionTarget::new(mime).ok()),
    )
}

/// Which MIME string to ask for a given target on an offer with `offered`.
#[derive(Clone, Debug, Eq, PartialEq)]
enum MimeChoice {
    /// Text target resolved through the existing text-MIME preference policy.
    Text(TextMime),
    /// Text target with no text MIME offered (data-control may still help).
    TextMissing,
    /// Arbitrary target whose exact advertised MIME is requested.
    Exact {
        mime: String,
        encoding: ForeignSelectionEncoding,
    },
    /// Non-text target not advertised by this offer.
    Missing,
}

fn choose_mime_for_target(offered: &[String], target: &SelectionTarget) -> MimeChoice {
    if is_internal_wayland_marker(target.as_str()) {
        return MimeChoice::Missing;
    }
    // GNU requests the literal target atom; if the offer advertises that
    // exact spelling, use its own payload rather than a preferred sibling.
    if offered.iter().any(|mime| mime == target.as_str()) {
        let mime = target.as_str().to_owned();
        let encoding = ForeignSelectionEncoding::from_wire_type(&mime);
        return MimeChoice::Exact { mime, encoding };
    }
    if is_text_mime_fallback_target(target) {
        return match TextMime::choose(offered) {
            Some(mime) => MimeChoice::Text(mime),
            None => MimeChoice::TextMissing,
        };
    }
    MimeChoice::Missing
}

fn transport_wayland(
    operation: SelectionOperation,
    detail: impl std::fmt::Display,
) -> SelectionError {
    SelectionError::Transport {
        operation,
        detail: detail.to_string(),
    }
}

impl ReaderState {
    fn handle_read(
        &mut self,
        selection: ClipboardSelection,
        offer: Option<SelectionOffer>,
        request: SelectionRequest,
        expires_at: Instant,
        reply: Sender<Result<SelectionReply, SelectionError>>,
    ) {
        if Instant::now() >= expires_at {
            let _ = reply.send(Err(SelectionError::TimedOut { timeout_ms: 0 }));
            return;
        }
        let offer_alive = offer.as_ref().filter(|offer| offer.is_alive());
        match request {
            SelectionRequest::Targets => {
                let Some(offer) = offer_alive else {
                    let _ = reply.send(Ok(SelectionReply::Absent(SelectionAbsence::NotObservable)));
                    return;
                };
                let targets = offer_target_list(offer.mime_types());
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
                let Some(offer) = offer_alive else {
                    if is_text_mime_fallback_target(&target) {
                        self.queue_fallback(selection, TextRead::NotObservable, expires_at, reply);
                    } else {
                        let _ =
                            reply.send(Ok(SelectionReply::Absent(SelectionAbsence::NotObservable)));
                    }
                    return;
                };
                match choose_mime_for_target(offer.mime_types(), &target) {
                    MimeChoice::Text(mime) => self.start_transfer(
                        selection,
                        offer,
                        mime.as_str().to_owned(),
                        mime.encoding(),
                        true,
                        expires_at,
                        reply,
                    ),
                    MimeChoice::TextMissing => self.queue_fallback(
                        selection,
                        TextRead::TargetUnavailable,
                        expires_at,
                        reply,
                    ),
                    MimeChoice::Exact { mime, encoding } => self.start_transfer(
                        selection,
                        offer,
                        mime,
                        encoding,
                        is_text_mime_fallback_target(&target),
                        expires_at,
                        reply,
                    ),
                    MimeChoice::Missing => {
                        let _ = reply.send(Ok(SelectionReply::Absent(
                            SelectionAbsence::TargetUnavailable,
                        )));
                    }
                }
            }
        }
    }

    fn start_transfer(
        &mut self,
        selection: ClipboardSelection,
        offer: &SelectionOffer,
        mime: String,
        encoding: ForeignSelectionEncoding,
        text_request: bool,
        expires_at: Instant,
        reply: Sender<Result<SelectionReply, SelectionError>>,
    ) {
        let (reader, writer) = match std::io::pipe() {
            Ok(pair) => pair,
            Err(err) => {
                let _ = reply.send(Err(transport_wayland(
                    SelectionOperation::Get,
                    format!("Wayland selection pipe: {err}"),
                )));
                return;
            }
        };
        if let Err(err) = set_non_blocking(reader.as_fd()) {
            let _ = reply.send(Err(transport_wayland(SelectionOperation::Get, err)));
            return;
        }
        let writer: std::os::fd::OwnedFd = writer.into();
        match offer.start_receive(&mime, writer) {
            Ok(()) => {
                let now = Instant::now();
                self.active_reads.push(ReadTransfer {
                    reader,
                    mime,
                    encoding,
                    bytes: Vec::new(),
                    idle_deadline: now + TRANSFER_IDLE_TIMEOUT,
                    hard_deadline: (now + MAX_TRANSFER_DURATION).min(expires_at),
                    reply: Some(reply),
                });
            }
            Err(SelectionReceiveError::Retired) => {
                if text_request {
                    self.queue_fallback(selection, TextRead::NotObservable, expires_at, reply);
                } else {
                    let _ = reply.send(Ok(SelectionReply::Absent(SelectionAbsence::NotObservable)));
                }
            }
            Err(err) => {
                let _ = reply.send(Err(transport_wayland(
                    SelectionOperation::Get,
                    format!("Wayland selection receive: {err}"),
                )));
            }
        }
    }

    /// Hand the absence to the data-control fallback, or answer it when the
    /// fallback cannot help.
    fn queue_fallback(
        &mut self,
        selection: ClipboardSelection,
        absence: TextRead,
        expires_at: Instant,
        reply: Sender<Result<SelectionReply, SelectionError>>,
    ) {
        if !selection.is_clipboard() {
            // Data-control speaks CLIPBOARD only; PRIMARY, SECONDARY, and
            // custom selections must never alias clipboard contents.
            self.reply_absence(selection, absence, reply, Ok(None));
            return;
        }
        let request = FallbackRequest {
            absence,
            expires_at,
            reply,
        };
        match &self.data_control {
            DataControl::Unavailable => self.reply_absence(
                selection,
                request.absence,
                request.reply,
                Err(transport_wayland(
                    SelectionOperation::Get,
                    "data-control is unavailable",
                )),
            ),
            DataControl::RetryAfter { retry_at, backoff } => {
                let now = Instant::now();
                if now < *retry_at {
                    self.reply_absence(
                        selection,
                        request.absence,
                        request.reply,
                        Err(transport_wayland(
                            SelectionOperation::Get,
                            "data-control connect is backing off after timeout",
                        )),
                    );
                } else {
                    let backoff = *backoff;
                    let deadline = now + DATA_CONTROL_CONNECT_TIMEOUT;
                    self.data_control =
                        match spawn_data_control_connector(Arc::clone(&self.display), deadline) {
                            Ok((receiver, handle)) => DataControl::Connecting {
                                receiver,
                                handle,
                                deadline,
                                backoff,
                            },
                            Err(err) => {
                                tracing::warn!(
                                    "clipboard data-control fallback unavailable: {err}"
                                );
                                DataControl::Unavailable
                            }
                        };
                    self.deferred_fallbacks.push_back(request);
                }
            }
            DataControl::Unbound => {
                let deadline = Instant::now() + DATA_CONTROL_CONNECT_TIMEOUT;
                self.data_control =
                    match spawn_data_control_connector(Arc::clone(&self.display), deadline) {
                        Ok((receiver, handle)) => DataControl::Connecting {
                            receiver,
                            handle,
                            deadline,
                            backoff: Duration::ZERO,
                        },
                        Err(err) => {
                            tracing::warn!("clipboard data-control fallback unavailable: {err}");
                            DataControl::Unavailable
                        }
                    };
                self.deferred_fallbacks.push_back(request);
            }
            DataControl::Connecting { .. } => self.deferred_fallbacks.push_back(request),
            DataControl::Bound(reader) => {
                if reader.is_busy() {
                    self.deferred_fallbacks.push_back(request);
                } else {
                    self.start_fallback(request);
                }
            }
        }
    }

    /// Answer every deferred fallback whose request deadline has passed.
    fn prune_deferred(&mut self, now: Instant) {
        let mut index = 0;
        while index < self.deferred_fallbacks.len() {
            if now >= self.deferred_fallbacks[index].expires_at {
                let request = self
                    .deferred_fallbacks
                    .remove(index)
                    .expect("index is in bounds");
                let _ = request
                    .reply
                    .send(Err(SelectionError::TimedOut { timeout_ms: 0 }));
            } else {
                index += 1;
            }
        }
    }

    fn start_fallback(&mut self, request: FallbackRequest) {
        let DataControl::Bound(reader) = &mut self.data_control else {
            self.deferred_fallbacks.push_back(request);
            return;
        };
        let now = Instant::now();
        if now >= request.expires_at {
            let _ = request
                .reply
                .send(Err(SelectionError::TimedOut { timeout_ms: 0 }));
            return;
        }
        match reader.begin(now, request.expires_at) {
            Ok(()) => self.active_fallback = Some(request),
            Err(err) => self.reply_absence(
                ClipboardSelection::Clipboard,
                request.absence,
                request.reply,
                Err(transport_wayland(SelectionOperation::Get, err)),
            ),
        }
    }

    fn reply_absence(
        &self,
        selection: ClipboardSelection,
        absence: TextRead,
        reply: Sender<Result<SelectionReply, SelectionError>>,
        data_control: Result<Option<TextRead>, SelectionError>,
    ) {
        let data_control = data_control.map_err(|err| err.to_string());
        let result = text_policy::wayland_read(selection, Ok(absence), || data_control);
        let sent = match result {
            Ok(read) => Ok(super::text_read_reply(read)),
            Err(detail) => Err(transport_wayland(SelectionOperation::Get, detail)),
        };
        let _ = reply.send(sent);
    }

    fn reap_finished_connectors(&mut self) {
        let mut index = 0;
        while index < self.exiting_connectors.len() {
            if self.exiting_connectors[index].is_finished() {
                let handle = self.exiting_connectors.swap_remove(index);
                let _ = handle.join();
            } else {
                index += 1;
            }
        }
    }

    fn retire_connector(&mut self, handle: JoinHandle<()>) {
        if handle.is_finished() {
            let _ = handle.join();
        } else {
            self.exiting_connectors.push(handle);
        }
    }

    /// Poll the connector thread and advance one data-control request.
    fn advance_data_control(&mut self, now: Instant) {
        self.reap_finished_connectors();
        let next_state = if matches!(self.data_control, DataControl::Connecting { .. }) {
            let DataControl::Connecting {
                receiver,
                handle,
                deadline,
                backoff,
            } = std::mem::replace(&mut self.data_control, DataControl::Unbound)
            else {
                unreachable!();
            };
            match receiver.try_recv() {
                Ok(Ok(Some(reader))) => {
                    self.retire_connector(handle);
                    DataControl::Bound(reader)
                }
                Ok(Ok(None)) => {
                    self.retire_connector(handle);
                    DataControl::Unavailable
                }
                Ok(Err(ConnectError::TimedOut)) => {
                    self.retire_connector(handle);
                    let next_backoff = next_retry_backoff(backoff);
                    tracing::warn!(
                        retry_in_ms = next_backoff.as_millis(),
                        "clipboard data-control connector timed out; scheduling backoff retry"
                    );
                    DataControl::RetryAfter {
                        retry_at: now + next_backoff,
                        backoff: next_backoff,
                    }
                }
                Ok(Err(ConnectError::Failed(err))) => {
                    self.retire_connector(handle);
                    tracing::warn!("clipboard data-control fallback unavailable: {err}");
                    DataControl::Unavailable
                }
                Err(TryRecvError::Disconnected) => {
                    self.retire_connector(handle);
                    tracing::warn!("clipboard data-control connector stopped");
                    DataControl::Unavailable
                }
                Err(TryRecvError::Empty) if now >= deadline => {
                    self.retire_connector(handle);
                    let next_backoff = next_retry_backoff(backoff);
                    tracing::warn!(
                        retry_in_ms = next_backoff.as_millis(),
                        "clipboard data-control connector timed out; scheduling backoff retry"
                    );
                    DataControl::RetryAfter {
                        retry_at: now + next_backoff,
                        backoff: next_backoff,
                    }
                }
                Err(TryRecvError::Empty) => DataControl::Connecting {
                    receiver,
                    handle,
                    deadline,
                    backoff,
                },
            }
        } else {
            std::mem::replace(&mut self.data_control, DataControl::Unbound)
        };
        self.data_control = next_state;

        // A read deferred while the fallback cannot help keeps its own
        // deadline; it must be answered even if the handshake never resolves.
        self.prune_deferred(now);

        if matches!(
            self.data_control,
            DataControl::Unavailable | DataControl::RetryAfter { .. }
        ) {
            while let Some(request) = self.deferred_fallbacks.pop_front() {
                self.reply_absence(
                    ClipboardSelection::Clipboard,
                    request.absence,
                    request.reply,
                    Err(transport_wayland(
                        SelectionOperation::Get,
                        "data-control is unavailable",
                    )),
                );
            }
        }

        let finished = match (&mut self.data_control, self.active_fallback.is_some()) {
            (DataControl::Bound(reader), true) => match reader.advance(now) {
                DcProgress::Pending => None,
                DcProgress::Finished(result) => Some(result),
            },
            _ => None,
        };
        if let Some(result) = finished
            && let Some(request) = self.active_fallback.take()
        {
            self.reply_absence(
                ClipboardSelection::Clipboard,
                request.absence,
                request.reply,
                result
                    .map(Some)
                    .map_err(|err| transport_wayland(SelectionOperation::Get, err)),
            );
        }

        if self.active_fallback.is_none()
            && let Some(request) = self.deferred_fallbacks.pop_front()
        {
            self.start_fallback(request);
        }
    }

    fn pump(&mut self, now: Instant) {
        let mut finished = Vec::new();
        let mut index = 0;
        while index < self.active_reads.len() {
            match pump_read(&mut self.active_reads[index], now) {
                PumpStep::Pending => index += 1,
                PumpStep::Done(outcome) => {
                    finished.push((self.active_reads.swap_remove(index), outcome));
                }
            }
        }
        for (transfer, outcome) in finished {
            let Some(reply) = transfer.reply else {
                continue;
            };
            match outcome {
                PumpOutcome::Complete(bytes) => {
                    let value = SelectionValue::Foreign {
                        data: SelectionData::Bytes(SelectionBytes::from_vec(bytes)),
                        encoding: transfer.encoding,
                    };
                    let _ = reply.send(Ok(SelectionReply::Data(value)));
                }
                PumpOutcome::Error(err) => {
                    let _ = reply.send(Err(transport_wayland(SelectionOperation::Get, err)));
                }
            }
        }
    }

    fn earliest_deadline(&self) -> Option<Instant> {
        self.active_reads
            .iter()
            .map(ReadTransfer::effective_deadline)
            .min()
    }

    fn shutdown(&mut self, reason: &str) {
        for mut read in self.active_reads.drain(..) {
            if let Some(reply) = read.reply.take() {
                let _ = reply.send(Err(transport_wayland(SelectionOperation::Get, reason)));
            }
        }
        if let Some(request) = self.active_fallback.take() {
            let _ = request
                .reply
                .send(Err(transport_wayland(SelectionOperation::Get, reason)));
        }
        for request in self.deferred_fallbacks.drain(..) {
            let _ = request
                .reply
                .send(Err(transport_wayland(SelectionOperation::Get, reason)));
        }
        if let DataControl::Connecting { handle, .. } =
            std::mem::replace(&mut self.data_control, DataControl::Unavailable)
        {
            self.retire_connector(handle);
        }
        // Join any already-finished connector handles; any handle still
        // unwinding is dropped (detached) here and exits by its bounded
        // connect deadline (<= DATA_CONTROL_CONNECT_TIMEOUT) while holding
        // only its shared `Arc<OwnedDisplayHandle>`.
        self.reap_finished_connectors();
    }
}

fn spawn_data_control_connector(
    display: Arc<OwnedDisplayHandle>,
    deadline: Instant,
) -> Result<
    (
        Receiver<Result<Option<DataControlReader>, ConnectError>>,
        JoinHandle<()>,
    ),
    String,
> {
    let (sender, receiver) = crossbeam_channel::bounded(1);
    let handle = std::thread::Builder::new()
        .name("neomacs-dc-connect".to_owned())
        .spawn(move || {
            let result = (|| {
                let RawDisplayHandle::Wayland(raw_display) = display
                    .display_handle()
                    .map_err(|err| {
                        ConnectError::Failed(format!("failed to access the native display: {err}"))
                    })?
                    .as_raw()
                else {
                    return Ok(None);
                };
                // SAFETY: `display` keeps the wl_display alive for the whole
                // connect; the shared Arc covers a detached worker too.
                unsafe { DataControlReader::connect(raw_display.display, deadline) }
            })();
            let _ = sender.send(result);
        })
        .map_err(|err| format!("failed to start the data-control connector: {err}"))?;
    Ok((receiver, handle))
}

fn pump_read(transfer: &mut ReadTransfer, now: Instant) -> PumpStep {
    let mut chunk = [0_u8; 8192];
    let mut read_this_turn = 0usize;
    loop {
        if now >= transfer.hard_deadline {
            return PumpStep::Done(PumpOutcome::Error(
                "Wayland selection transfer timed out".to_owned(),
            ));
        }
        if read_this_turn >= MAX_PUMP_BYTES_PER_TURN {
            return PumpStep::Pending;
        }
        match transfer.reader.read(&mut chunk) {
            Ok(0) => {
                return PumpStep::Done(PumpOutcome::Complete(std::mem::take(&mut transfer.bytes)));
            }
            Ok(n) => {
                if transfer.bytes.len().saturating_add(n) > MAX_SELECTION_BYTES {
                    return PumpStep::Done(PumpOutcome::Error(
                        "Wayland selection transfer exceeded size limit".to_owned(),
                    ));
                }
                transfer.bytes.extend_from_slice(&chunk[..n]);
                read_this_turn += n;
                transfer.idle_deadline = now + TRANSFER_IDLE_TIMEOUT;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                if now >= transfer.effective_deadline() {
                    return PumpStep::Done(PumpOutcome::Error(
                        "Wayland selection transfer timed out".to_owned(),
                    ));
                }
                return PumpStep::Pending;
            }
            Err(err) => {
                return PumpStep::Done(PumpOutcome::Error(format!(
                    "Wayland selection read: {err}"
                )));
            }
        }
    }
}

fn set_non_blocking(fd: BorrowedFd<'_>) -> Result<(), String> {
    let flags = fcntl_getfl(fd).map_err(|err| err.to_string())?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK).map_err(|err| err.to_string())
}

fn drain_wake_pipe(wake_rx: &mut PipeReader) {
    let mut buffer = [0_u8; 256];
    loop {
        match wake_rx.read(&mut buffer) {
            Ok(0) => return,
            Ok(_) => continue,
            Err(err) if err.kind() == ErrorKind::WouldBlock => return,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
    }
}

fn run_worker(
    display: Arc<OwnedDisplayHandle>,
    commands: Receiver<ReadCommand>,
    mut wake_rx: PipeReader,
    done: Sender<()>,
) {
    let mut state = ReaderState {
        data_control: DataControl::Unbound,
        active_reads: Vec::new(),
        active_fallback: None,
        deferred_fallbacks: VecDeque::new(),
        exiting_connectors: Vec::new(),
        display,
    };

    loop {
        drain_wake_pipe(&mut wake_rx);
        loop {
            match commands.try_recv() {
                Ok(ReadCommand::Read {
                    selection,
                    offer,
                    request,
                    expires_at,
                    reply,
                }) => state.handle_read(selection, offer, request, expires_at, reply),
                Ok(ReadCommand::Exit) => {
                    state.shutdown("Wayland selection reader stopped");
                    let _ = done.send(());
                    return;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    state.shutdown("Wayland selection reader stopped");
                    let _ = done.send(());
                    return;
                }
            }
        }

        let now = Instant::now();
        state.pump(now);
        state.advance_data_control(now);

        let mut timeout = state
            .earliest_deadline()
            .map(|deadline| deadline.saturating_duration_since(Instant::now()));
        if matches!(state.data_control, DataControl::Connecting { .. })
            || state.active_fallback.is_some()
            || !state.deferred_fallbacks.is_empty()
            || !state.exiting_connectors.is_empty()
        {
            timeout =
                Some(timeout.map_or(DATA_CONTROL_TICK, |current| current.min(DATA_CONTROL_TICK)));
        }

        let mut pollfds = Vec::with_capacity(4 + state.active_reads.len());
        pollfds.push(PollFd::new(&wake_rx, PollFlags::IN));
        for read in &state.active_reads {
            pollfds.push(PollFd::new(&read.reader, PollFlags::IN));
        }
        let data_control_fds = match &state.data_control {
            DataControl::Bound(reader) => Some((reader.connection_fd(), reader.transfer_fd())),
            _ => None,
        };
        if let Some((connection_fd, transfer_fd)) = &data_control_fds {
            pollfds.push(PollFd::new(connection_fd, PollFlags::IN));
            if let Some(fd) = transfer_fd {
                pollfds.push(PollFd::new(fd, PollFlags::IN));
            }
        }
        let timespec = timeout.map(|timeout| {
            Timespec::try_from(timeout).unwrap_or(Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            })
        });
        match poll(&mut pollfds, timespec.as_ref()) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => {
                state.shutdown(&format!("Wayland selection reader poll: {err}"));
                let _ = done.send(());
                return;
            }
        }
    }
}

/// Handle to the foreign-selection reader. It owns no selection object; offers
/// carry the Winit connection needed to start a read.
pub(crate) struct WinitWaylandClient {
    commands: Sender<ReadCommand>,
    wake_tx: Mutex<PipeWriter>,
    worker: Option<JoinHandle<()>>,
    done: Receiver<()>,
}

impl WinitWaylandClient {
    /// Start the reader. It shares ownership of `display` for its lifetime.
    pub(super) fn new(display: OwnedDisplayHandle) -> Result<Self, String> {
        let (wake_rx, wake_tx) =
            std::io::pipe().map_err(|err| format!("Wayland selection wake pipe: {err}"))?;
        set_non_blocking(wake_rx.as_fd())?;
        set_non_blocking(wake_tx.as_fd())?;

        let (commands, receiver) = crossbeam_channel::unbounded();
        let (done_tx, done) = crossbeam_channel::bounded(1);
        let worker = std::thread::Builder::new()
            .name("neomacs-wl-selection-reader".to_owned())
            .spawn(move || run_worker(Arc::new(display), receiver, wake_rx, done_tx))
            .map_err(|err| format!("failed to start the Wayland selection reader: {err}"))?;

        Ok(Self {
            commands,
            wake_tx: Mutex::new(wake_tx),
            worker: Some(worker),
            done,
        })
    }

    fn wake(&self) {
        if let Ok(mut tx) = self.wake_tx.lock() {
            let _ = tx.write(&WAKE_BYTE);
        }
    }

    /// Start reading `selection` from `offer` (or the data-control fallback).
    ///
    /// The reply goes straight to the caller's evaluator channel when the
    /// transfer finishes; the display thread never waits on it.
    pub(crate) fn start_read(
        &self,
        selection: ClipboardSelection,
        offer: Option<SelectionOffer>,
        request: SelectionRequest,
        expires_at: Instant,
        reply: Sender<Result<SelectionReply, SelectionError>>,
    ) {
        let operation = match &request {
            SelectionRequest::Targets => SelectionOperation::Targets,
            SelectionRequest::Timestamp | SelectionRequest::Target(_) => SelectionOperation::Get,
        };
        match self.commands.send(ReadCommand::Read {
            selection,
            offer,
            request,
            expires_at,
            reply,
        }) {
            Ok(()) => self.wake(),
            Err(crossbeam_channel::SendError(ReadCommand::Read { reply, .. })) => {
                let _ = reply.send(Err(transport_wayland(
                    operation,
                    "Wayland selection reader is unavailable",
                )));
            }
            Err(_) => unreachable!("start_read only sends read commands"),
        }
    }
}

/// Join `worker` only after it acknowledged shutdown within `timeout`.
///
/// A hung compositor can leave the worker blocked in a data-control step.
/// The worker owns a display reference of its own, so detaching it is safe;
/// this never waits longer than `timeout`.
fn join_bounded(done: &Receiver<()>, worker: JoinHandle<()>, timeout: Duration) -> bool {
    if done.recv_timeout(timeout).is_err() {
        tracing::warn!("Wayland selection reader did not stop promptly; detaching it");
        return false;
    }
    if worker.join().is_err() {
        tracing::warn!("Wayland selection reader panicked");
    }
    true
}

impl Drop for WinitWaylandClient {
    fn drop(&mut self) {
        let _ = self.commands.send(ReadCommand::Exit);
        self.wake();
        if let Some(worker) = self.worker.take() {
            join_bounded(&self.done, worker, WORKER_SHUTDOWN_TIMEOUT);
        }
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::join_bounded;
    use crossbeam_channel::bounded;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn a_worker_that_acknowledges_is_joined() {
        let (done_tx, done) = bounded(1);
        let worker = thread::spawn(move || {
            let _ = done_tx.send(());
        });
        assert!(join_bounded(&done, worker, Duration::from_secs(5)));
    }

    #[test]
    fn a_silent_worker_is_detached_within_the_deadline() {
        let (_done_tx, done) = bounded(1);
        let worker = thread::spawn(|| thread::sleep(Duration::from_secs(5)));
        let started = Instant::now();
        assert!(!join_bounded(&done, worker, Duration::from_millis(50)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn data_control_retry_backoff_doubles_and_caps() {
        let b1 = super::next_retry_backoff(Duration::ZERO);
        assert_eq!(b1, super::DATA_CONTROL_RETRY_INITIAL);
        let b2 = super::next_retry_backoff(b1);
        assert_eq!(b2, b1 * 2);
        let capped = super::next_retry_backoff(super::DATA_CONTROL_RETRY_MAX);
        assert_eq!(capped, super::DATA_CONTROL_RETRY_MAX);
    }

    #[test]
    fn reader_state_declares_data_control_before_display_handle_for_drop_order() {
        // `DataControlReader` borrows the Wayland display handle; Rust drops
        // struct fields in declaration order, so `data_control` must drop
        // strictly before `display`. Pin both the runtime drop sequence and
        // `ReaderState`'s actual field layout offset/order contract.
        use std::sync::{Arc, Mutex};
        struct DropRecorder {
            label: &'static str,
            log: Arc<Mutex<Vec<&'static str>>>,
        }
        impl Drop for DropRecorder {
            fn drop(&mut self) {
                self.log.lock().unwrap().push(self.label);
            }
        }
        struct Mirror {
            _data_control: DropRecorder,
            _display: DropRecorder,
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        {
            let _mirror = Mirror {
                _data_control: DropRecorder {
                    label: "data_control",
                    log: Arc::clone(&log),
                },
                _display: DropRecorder {
                    label: "display",
                    log: Arc::clone(&log),
                },
            };
        }
        assert_eq!(*log.lock().unwrap(), vec!["data_control", "display"]);
        // Also verify `ReaderState` keeps `data_control` declared ahead of `display`.
        let src = include_str!("wayland_clipboard.rs");
        let start = src.find("struct ReaderState {").expect("ReaderState");
        let end = src[start..].find('}').expect("ReaderState closing brace");
        let body = &src[start..start + end];
        let dc_pos = body.find("data_control:").expect("data_control field");
        let disp_pos = body.find("display:").expect("display field");
        assert!(
            dc_pos < disp_pos,
            "ReaderState must declare data_control before display so it drops first"
        );
    }
}

#[cfg(test)]
#[path = "tests/wayland_clipboard_test.rs"]
mod tests;
