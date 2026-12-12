//! Foreign Wayland selection pipe reader.
//!
//! Winit owns the only per-seat selection devices for both
//! `Selection::Clipboard` and `Selection::Primary`. This worker owns no
//! protocol objects and no event queue. It starts one transfer on a
//! [`SelectionOffer`] that the display thread snapshotted, pumps the pipe
//! non-blockingly, and consults the data-control reader when a CLIPBOARD offer
//! is absent or unreadable (the documented focus-independent path).

use super::text_policy::{self, TextMime, TextRead};
use crate::thread_comm::ClipboardSelection;
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use neomacs_display_protocol::SelectionValue;
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::io::{ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use winit::event_loop::OwnedDisplayHandle;
use winit::platform::wayland::{SelectionOffer, SelectionReceiveError};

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

/// One request to read a selection the display thread could not serve by an
/// offer. The worker replies with the evaluator-facing value or absence.
pub(super) enum ReadCommand {
    Read {
        selection: ClipboardSelection,
        offer: Option<SelectionOffer>,
        reply: Sender<Result<Option<SelectionValue>, String>>,
    },
    Exit,
}

struct ReadTransfer {
    reader: PipeReader,
    mime: TextMime,
    bytes: Vec<u8>,
    idle_deadline: Instant,
    hard_deadline: Instant,
    reply: Option<Sender<Result<Option<SelectionValue>, String>>>,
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

/// Lazily bound data-control reader; see `wayland_data_control`.
enum DataControl {
    Unbound,
    Unavailable,
    Bound(super::wayland_data_control::DataControlReader),
}

struct ReaderState {
    /// The display owner, moved into the worker so the `wl_display` outlives
    /// every data-control connection this thread creates.
    display: OwnedDisplayHandle,
    data_control: DataControl,
    active_reads: Vec<ReadTransfer>,
}

impl ReaderState {
    fn start_read(
        &mut self,
        selection: ClipboardSelection,
        offer: Option<SelectionOffer>,
        reply: Sender<Result<Option<SelectionValue>, String>>,
    ) {
        let Some(offer) = offer else {
            self.reply_absence(selection, TextRead::NotObservable, reply);
            return;
        };
        if !offer.is_alive() {
            self.reply_absence(selection, TextRead::NotObservable, reply);
            return;
        }
        let Some(mime) = TextMime::choose(offer.mime_types()) else {
            self.reply_absence(selection, TextRead::TargetUnavailable, reply);
            return;
        };
        let (reader, writer) = match std::io::pipe() {
            Ok(pair) => pair,
            Err(err) => {
                let _ = reply.send(Err(format!("Wayland selection pipe: {err}")));
                return;
            }
        };
        if let Err(err) = set_non_blocking(reader.as_fd()) {
            let _ = reply.send(Err(format!("Wayland selection reader: {err}")));
            return;
        }
        let writer: std::os::fd::OwnedFd = writer.into();
        match offer.start_receive(mime.as_str(), writer) {
            Ok(()) => {
                let now = Instant::now();
                self.active_reads.push(ReadTransfer {
                    reader,
                    mime,
                    bytes: Vec::new(),
                    idle_deadline: now + TRANSFER_IDLE_TIMEOUT,
                    hard_deadline: now + MAX_TRANSFER_DURATION,
                    reply: Some(reply),
                });
            }
            Err(SelectionReceiveError::Retired) => {
                self.reply_absence(selection, TextRead::NotObservable, reply);
            }
            Err(err) => {
                let _ = reply.send(Err(format!("Wayland selection receive: {err}")));
            }
        }
    }

    /// Apply the documented data-control fallback to an absence.
    fn reply_absence(
        &mut self,
        selection: ClipboardSelection,
        absence: TextRead,
        reply: Sender<Result<Option<SelectionValue>, String>>,
    ) {
        let result = text_policy::wayland_read(selection, Ok(absence), || self.data_control_text());
        let _ = reply.send(result.map(TextRead::into_option));
    }

    fn data_control_text(&mut self) -> Result<Option<TextRead>, String> {
        if matches!(self.data_control, DataControl::Unbound) {
            self.data_control = match self.bind_data_control() {
                Ok(Some(reader)) => DataControl::Bound(reader),
                Ok(None) => DataControl::Unavailable,
                Err(err) => {
                    tracing::warn!("clipboard data-control fallback unavailable: {err}");
                    DataControl::Unavailable
                }
            };
        }
        match &mut self.data_control {
            DataControl::Bound(reader) => Ok(Some(reader.read_text()?)),
            DataControl::Unbound | DataControl::Unavailable => Ok(None),
        }
    }

    fn bind_data_control(
        &self,
    ) -> Result<Option<super::wayland_data_control::DataControlReader>, String> {
        let RawDisplayHandle::Wayland(raw_display) = self
            .display
            .display_handle()
            .map_err(|err| format!("failed to access the native display: {err}"))?
            .as_raw()
        else {
            return Ok(None);
        };
        // SAFETY: the worker owns the display for the reader's whole lifetime.
        unsafe { super::wayland_data_control::DataControlReader::connect(raw_display.display) }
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
                    let value = transfer.mime.into_foreign_value(bytes);
                    let _ = reply.send(Ok(Some(value)));
                }
                PumpOutcome::Error(err) => {
                    let _ = reply.send(Err(err));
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
                let _ = reply.send(Err(reason.to_owned()));
            }
        }
    }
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
    display: OwnedDisplayHandle,
    commands: Receiver<ReadCommand>,
    mut wake_rx: PipeReader,
) {
    let mut state = ReaderState {
        display,
        data_control: DataControl::Unbound,
        active_reads: Vec::new(),
    };

    loop {
        drain_wake_pipe(&mut wake_rx);
        loop {
            match commands.try_recv() {
                Ok(ReadCommand::Read {
                    selection,
                    offer,
                    reply,
                }) => state.start_read(selection, offer, reply),
                Ok(ReadCommand::Exit) => {
                    state.shutdown("Wayland selection reader stopped");
                    return;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    state.shutdown("Wayland selection reader stopped");
                    return;
                }
            }
        }

        let now = Instant::now();
        state.pump(now);

        let timeout = state.earliest_deadline().map(|deadline| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            Timespec::try_from(remaining).unwrap_or(Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            })
        });

        let mut pollfds = Vec::with_capacity(1 + state.active_reads.len());
        pollfds.push(PollFd::new(&wake_rx, PollFlags::IN));
        for read in &state.active_reads {
            pollfds.push(PollFd::new(&read.reader, PollFlags::IN));
        }
        match poll(&mut pollfds, timeout.as_ref()) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => {
                state.shutdown(&format!("Wayland selection reader poll: {err}"));
                return;
            }
        }
    }
}

/// Handle to the foreign-selection reader. It owns no protocol object; offers
/// carry the Winit connection needed to start a read.
pub(crate) struct WinitWaylandClient {
    commands: Sender<ReadCommand>,
    wake_tx: Mutex<PipeWriter>,
    worker: Option<JoinHandle<()>>,
}

impl WinitWaylandClient {
    /// Start the reader. It owns `display` for its whole lifetime.
    pub(super) fn new(display: OwnedDisplayHandle) -> Result<Self, String> {
        let (wake_rx, wake_tx) =
            std::io::pipe().map_err(|err| format!("Wayland selection wake pipe: {err}"))?;
        set_non_blocking(wake_rx.as_fd())?;
        set_non_blocking(wake_tx.as_fd())?;

        let (commands, receiver) = crossbeam_channel::unbounded();
        let worker = std::thread::Builder::new()
            .name("neomacs-wl-selection-reader".to_owned())
            .spawn(move || run_worker(display, receiver, wake_rx))
            .map_err(|err| format!("failed to start the Wayland selection reader: {err}"))?;

        Ok(Self {
            commands,
            wake_tx: Mutex::new(wake_tx),
            worker: Some(worker),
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
        reply: Sender<Result<Option<SelectionValue>, String>>,
    ) {
        match self.commands.send(ReadCommand::Read {
            selection,
            offer,
            reply,
        }) {
            Ok(()) => self.wake(),
            Err(crossbeam_channel::SendError(ReadCommand::Read { reply, .. })) => {
                let _ = reply.send(Err("Wayland selection reader is unavailable".to_owned()));
            }
            Err(_) => unreachable!("start_read only sends read commands"),
        }
    }
}

impl Drop for WinitWaylandClient {
    fn drop(&mut self) {
        let _ = self.commands.send(ReadCommand::Exit);
        self.wake();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
#[path = "tests/wayland_clipboard_test.rs"]
mod tests;
