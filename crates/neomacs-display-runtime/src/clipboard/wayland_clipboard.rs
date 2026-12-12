//! Native Wayland `wl_data_device` + `zwp_primary_selection_device_v1`
//! clipboard backend.
//!
//! Replaces `smithay-clipboard` so Neomacs matches GNU Emacs's selection
//! semantics (`src/pgtkselect.c` + `lisp/select.el`):
//!
//! * when this process owns the selection (an uncancelled source is live),
//!   reads are served locally as plain verbatim text (`SelectionValue::Decoded`)
//!   without a pipe round-trip (`lisp/term/neo-win.el` pairs that with the
//!   stored Lisp string to preserve text properties and `eq` identity);
//! * foreign selections transfer raw wire bytes (`SelectionValue::ForeignBytes`)
//!   with no Rust-side universal-newline rewriting so Lisp decodes them with
//!   `selection-coding-system`, `next-selection-coding-system`,
//!   `inhibit-eol-conversion`, and GNU's `decode_eol` rules (#951);
//! * `wl_keyboard::enter` records the active seat alongside `has_focus` and
//!   `latest_serial`, so clipboard stores work as soon as a window is focused;
//! * both `CLIPBOARD` and `PRIMARY` support disowning (`set_selection(None)`)
//!   and report `SelectionOwner::ThisProcess` while our source is live;
//! * reads and writes are multiplexed non-blockingly in one poll loop with
//!   bounded per-turn budgets, size caps, and inactivity/total timeouts, so
//!   self-paste never deadlocks and stalled or streaming foreign owners cannot
//!   wedge the worker or display shutdown.

use super::text_policy::{TextMime, TextRead};
use crate::thread_comm::ClipboardSelection;
use winit::platform::wayland::{ClipboardOffer, ClipboardReceiveBound, ClipboardReceiveError};

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use neomacs_display_protocol::{SelectionOwner, SelectionValue};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::{ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wayland_backend::client::{Backend, InvalidId, ObjectId, WaylandError};
use wayland_client::protocol::{
    wl_callback, wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source,
    wl_keyboard, wl_pointer, wl_registry, wl_seat,
};
use wayland_client::{
    Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
    event_created_child,
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
    zwp_primary_selection_offer_v1, zwp_primary_selection_source_v1,
};

/// Inactivity timeout for a selection transfer (reset whenever bytes flow) and
/// timeout for a single compositor `wl_display.sync` round-trip.
const TRANSFER_IDLE_TIMEOUT: Duration = Duration::from_secs(3);

/// Hard wall-clock cap on a single selection transfer, slightly under the Lisp
/// side's 5 s `CLIPBOARD_REPLY_TIMEOUT` (`crates/neomacs/src/main.rs:1229`) so
/// a trickling foreign owner returns a deterministic worker error before the
/// caller times out.
const MAX_TRANSFER_DURATION: Duration = Duration::from_millis(4_500);

/// Maximum bytes drained from one read pipe per event-loop turn so a fast
/// streaming foreign owner cannot starve `Command::Exit` or concurrent writes.
const MAX_PUMP_BYTES_PER_TURN: usize = 256 * 1024;

/// Hard size cap on a single incoming foreign selection (64 MiB).
const MAX_SELECTION_BYTES: usize = 64 * 1024 * 1024;

/// Cap on concurrently retained uncancelled sources per selection so silently
/// rejected compositor serials cannot accumulate unboundedly in memory.
const MAX_LIVE_SOURCES: usize = 4;

/// Wakeup byte written to the worker's self-pipe when a command is queued.
const WAKE_BYTE: [u8; 1] = [1];

#[derive(Default)]
struct OfferMimes(Mutex<Vec<String>>);

impl OfferMimes {
    fn push(&self, mime: String) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(mime);
    }

    fn snapshot(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

struct SourceText {
    text: Arc<str>,
    /// Private per-source MIME offered alongside `TextMime::ALL` so we can
    /// prove whether the compositor's current `selection` offer belongs to
    /// this exact source (ruling out silently rejected `set_selection` calls,
    /// including a rejected first store when no earlier source existed).
    marker_mime: String,
}

struct SyncToken(u64);

enum WorkerCommand {
    Store {
        selection: ClipboardSelection,
        text: Option<String>,
        reply: Sender<Result<(), String>>,
    },
    Load {
        selection: ClipboardSelection,
        focused: Option<ClipboardOffer>,
        reply: Sender<Result<TextRead, String>>,
    },
    Owner {
        selection: ClipboardSelection,
        reply: Sender<Result<SelectionOwner, String>>,
    },
    Exit,
}

enum PendingSync {
    Store {
        selection: ClipboardSelection,
        candidate_id: Option<ObjectId>,
        reply: Sender<Result<(), String>>,
        deadline: Instant,
    },
    Load {
        selection: ClipboardSelection,
        focused: Option<ClipboardOffer>,
        reply: Sender<Result<TextRead, String>>,
        deadline: Instant,
    },
    Owner {
        selection: ClipboardSelection,
        reply: Sender<Result<SelectionOwner, String>>,
        deadline: Instant,
    },
}

impl PendingSync {
    fn deadline(&self) -> Instant {
        match self {
            Self::Store { deadline, .. }
            | Self::Load { deadline, .. }
            | Self::Owner { deadline, .. } => *deadline,
        }
    }

    fn fail(self, message: &str) {
        match self {
            Self::Store { reply, .. } => {
                let _ = reply.send(Err(message.to_owned()));
            }
            Self::Load { reply, .. } => {
                let _ = reply.send(Err(message.to_owned()));
            }
            Self::Owner { reply, .. } => {
                let _ = reply.send(Err(message.to_owned()));
            }
        }
    }
}

struct ReadTransfer {
    reader: PipeReader,
    mime: TextMime,
    bytes: Vec<u8>,
    idle_deadline: Instant,
    hard_deadline: Instant,
    reply: Option<Sender<Result<TextRead, String>>>,
}

impl ReadTransfer {
    fn effective_deadline(&self) -> Instant {
        self.idle_deadline.min(self.hard_deadline)
    }
}

struct WriteTransfer {
    writer: File,
    bytes: Arc<str>,
    written: usize,
    idle_deadline: Instant,
    hard_deadline: Instant,
}

impl WriteTransfer {
    fn effective_deadline(&self) -> Instant {
        self.idle_deadline.min(self.hard_deadline)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TransferStep {
    Pending,
    Finished,
}

/// Pure seat-focus tracker separated so seat serial/focus transitions are
/// directly unit-testable without a live Wayland compositor.
#[derive(Debug, Default)]
struct FocusTracker {
    has_focus: bool,
    latest_serial: u32,
}

impl FocusTracker {
    fn on_keyboard_enter(&mut self, serial: u32) {
        self.has_focus = true;
        self.latest_serial = serial;
    }

    fn on_keyboard_leave(&mut self) {
        self.has_focus = false;
        self.latest_serial = 0;
    }

    fn on_input_serial(&mut self, serial: u32) {
        self.latest_serial = serial;
    }
}

struct SeatEntry {
    global_name: u32,
    seat: wl_seat::WlSeat,
    has_keyboard_capability: bool,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    data_device: Option<wl_data_device::WlDataDevice>,
    primary_device: Option<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1>,
    focus: FocusTracker,
    pending_data_offers: Vec<wl_data_offer::WlDataOffer>,
    selection_offer: Option<wl_data_offer::WlDataOffer>,
    drag_offer: Option<wl_data_offer::WlDataOffer>,
    pending_primary_offers: Vec<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1>,
    primary_offer: Option<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1>,
}

/// CLIPBOARD read source.
///
/// [`ClipboardRead::Focused`] is transferred with [`ClipboardOffer::receive`],
/// which reports a destroyed proxy as [`ClipboardReceiveError::Retired`].
/// [`ClipboardRead::Secondary`] is the one fallback, and the path used when
/// the snapshot is missing, dead, or for another seat. That request goes
/// through [`Proxy::send_request`] so a dead id is not a zero-byte read.
enum ClipboardRead {
    Focused(ClipboardOffer),
    Secondary(wl_data_offer::WlDataOffer, Vec<String>),
}

impl SeatEntry {
    fn new(global_name: u32, seat: wl_seat::WlSeat) -> Self {
        Self {
            global_name,
            seat,
            has_keyboard_capability: false,
            keyboard: None,
            pointer: None,
            data_device: None,
            primary_device: None,
            focus: FocusTracker::default(),
            pending_data_offers: Vec::new(),
            selection_offer: None,
            drag_offer: None,
            pending_primary_offers: Vec::new(),
            primary_offer: None,
        }
    }

    /// Weston (including WSLg) sends a selection to both devices but only
    /// services the last offer. Reading the other can look like empty text.
    ///
    /// Winit snapshots the most recently focused seat before our display
    /// sync. The snapshot carries that seat, and a snapshot for a different
    /// seat is ignored. A selection the compositor has already sent, but
    /// Winit has not dispatched, is not in the snapshot. On compositors that
    /// notify both devices the secondary offer may then be newer. Closing
    /// that window means reading only Winit's device; this worker still binds
    /// a second `wl_data_device` so a retired snapshot can fall back once.
    fn clipboard_offer(&self, focused: Option<ClipboardOffer>) -> Option<ClipboardRead> {
        if let Some(focused) =
            focused.filter(|snapshot| snapshot.is_alive() && snapshot.seat() == &self.seat.id())
        {
            return Some(ClipboardRead::Focused(focused));
        }
        let offer = self.selection_offer.as_ref()?;
        let mimes = offer
            .data::<OfferMimes>()
            .map(OfferMimes::snapshot)
            .unwrap_or_default();
        Some(ClipboardRead::Secondary(offer.clone(), mimes))
    }

    /// Send `wl_data_offer.receive` on this worker's offer.
    ///
    /// One request. `InvalidId` is not an empty selection: the caller already
    /// used this offer as the fallback, or the snapshot was never alive.
    fn receive_secondary(
        &self,
        offer: &wl_data_offer::WlDataOffer,
        mime: TextMime,
        writer: BorrowedFd<'_>,
    ) -> Result<TextMime, TextRead> {
        offer
            .send_request(wl_data_offer::Request::Receive {
                mime_type: mime.as_str().to_owned(),
                fd: writer,
            })
            .map(|()| mime)
            .map_err(|InvalidId| {
                if self.selection_offer.is_none() {
                    TextRead::NoSelection
                } else {
                    TextRead::NotObservable
                }
            })
    }

    fn clear_data_offers(&mut self) {
        if let Some(offer) = self.selection_offer.take() {
            offer.destroy();
        }
        if let Some(offer) = self.drag_offer.take() {
            offer.destroy();
        }
        for offer in self.pending_data_offers.drain(..) {
            offer.destroy();
        }
    }

    fn clear_primary_offers(&mut self) {
        if let Some(offer) = self.primary_offer.take() {
            offer.destroy();
        }
        for offer in self.pending_primary_offers.drain(..) {
            offer.destroy();
        }
    }

    fn release_keyboard_resources(&mut self) {
        self.has_keyboard_capability = false;
        self.focus.on_keyboard_leave();
        self.clear_data_offers();
        self.clear_primary_offers();
        if let Some(device) = self.data_device.take()
            && device.version() >= 2
        {
            device.release();
        }
        if let Some(device) = self.primary_device.take() {
            device.destroy();
        }
        if let Some(keyboard) = self.keyboard.take()
            && keyboard.version() >= 3
        {
            keyboard.release();
        }
    }

    fn release_pointer(&mut self) {
        if let Some(pointer) = self.pointer.take()
            && pointer.version() >= 3
        {
            pointer.release();
        }
    }

    fn destroy_all(&mut self) {
        self.release_keyboard_resources();
        self.release_pointer();
        if self.seat.version() >= 5 {
            self.seat.release();
        }
    }
}

/// One retained Wayland selection source plus whether it survived its
/// `wl_display.sync` round-trip as the sole active owner.
#[derive(Debug)]
struct LiveSource<T> {
    source: T,
    confirmed: bool,
}

/// Bounded list of live selection sources for one Wayland selection.
///
/// Invariants:
/// * a confirmed active owner at index 0 is never evicted by unconfirmed stores;
/// * a candidate that still sits behind an existing source after its
///   `wl_display.sync` round-trip was silently rejected by the compositor (e.g.
///   bad/superseded serial) and is pruned immediately so it can never shadow a
///   future foreign paste once the live owner is cancelled.
#[derive(Debug)]
struct LiveSourceList<T> {
    entries: Vec<LiveSource<T>>,
}

impl<T> Default for LiveSourceList<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<T: PartialEq> LiveSourceList<T> {
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn push(&mut self, source: T, mut destroy: impl FnMut(T)) {
        while self.entries.len() >= MAX_LIVE_SOURCES {
            // Never evict a confirmed active owner at index 0; drop the oldest
            // unconfirmed candidate instead.
            let evict_idx = self
                .entries
                .iter()
                .position(|entry| !entry.confirmed)
                .unwrap_or(self.entries.len() - 1);
            let evicted = self.entries.remove(evict_idx);
            destroy(evicted.source);
        }
        self.entries.push(LiveSource {
            source,
            confirmed: false,
        });
    }

    fn reconcile_store_sync(
        &mut self,
        mut matches_candidate: impl FnMut(&T) -> bool,
        focused_offer_mimes: Option<Option<&[String]>>,
        marker_of: impl Fn(&T) -> Option<&str>,
        mut destroy: impl FnMut(T),
    ) {
        let Some(idx) = self
            .entries
            .iter()
            .position(|entry| matches_candidate(&entry.source))
        else {
            return;
        };
        if let Some(offer_mimes) = focused_offer_mimes {
            let accepted = offer_mimes.is_some_and(|mimes| {
                marker_of(&self.entries[idx].source)
                    .is_some_and(|marker| mimes.iter().any(|mime| mime == marker))
            });
            if accepted {
                self.entries[idx].confirmed = true;
            } else {
                // While focused, the compositor's current selection offer does
                // not carry this source's private marker MIME (either a foreign
                // owner or an older own source remains active, or the selection
                // is empty).  Prune the silently rejected candidate immediately.
                let rejected = self.entries.remove(idx);
                destroy(rejected.source);
            }
            return;
        }
        if idx == 0 {
            self.entries[0].confirmed = true;
        } else {
            let rejected = self.entries.remove(idx);
            destroy(rejected.source);
        }
    }

    fn find_by_marker<'a>(
        &'a self,
        offer_mimes: &[String],
        marker_of: impl Fn(&T) -> Option<&str>,
    ) -> Option<&'a T> {
        self.entries.iter().rev().find_map(|entry| {
            let marker = marker_of(&entry.source)?;
            offer_mimes
                .iter()
                .any(|mime| mime == marker)
                .then_some(&entry.source)
        })
    }

    fn on_cancelled(&mut self, cancelled: &T) -> bool {
        if let Some(idx) = self
            .entries
            .iter()
            .position(|entry| &entry.source == cancelled)
        {
            self.entries.remove(idx);
            true
        } else {
            false
        }
    }

    fn drain_all(&mut self, mut destroy: impl FnMut(T)) {
        for entry in self.entries.drain(..) {
            destroy(entry.source);
        }
    }
}

struct WorkerState {
    connection: Connection,
    qh: QueueHandle<Self>,
    data_device_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    primary_manager:
        Option<zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1>,
    seats: HashMap<ObjectId, SeatEntry>,
    latest_seat: Option<ObjectId>,
    clipboard_sources: LiveSourceList<wl_data_source::WlDataSource>,
    primary_sources: LiveSourceList<zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1>,
    next_source_token: u64,
    next_sync_id: u64,
    pending_syncs: HashMap<u64, PendingSync>,
    active_reads: Vec<ReadTransfer>,
    active_writes: Vec<WriteTransfer>,
    exit: bool,
}

impl WorkerState {
    fn new(connection: Connection, qh: QueueHandle<Self>) -> Self {
        Self {
            connection,
            qh,
            data_device_manager: None,
            primary_manager: None,
            seats: HashMap::new(),
            latest_seat: None,
            clipboard_sources: LiveSourceList::default(),
            primary_sources: LiveSourceList::default(),
            next_source_token: 1,
            next_sync_id: 1,
            pending_syncs: HashMap::new(),
            active_reads: Vec::new(),
            active_writes: Vec::new(),
            exit: false,
        }
    }

    fn next_marker_mime(&mut self) -> String {
        let token = self.next_source_token;
        self.next_source_token = self.next_source_token.wrapping_add(1).max(1);
        format!(
            "application/x-neomacs-selection-owner-{}-{token}",
            std::process::id()
        )
    }

    /// Snapshot the current selection offer's MIME list on the active focused
    /// seat: `None` means unfocused / unobservable; `Some(None)` means focused
    /// with no selection owner; `Some(Some(mimes))` means focused with a live
    /// selection offer advertising `mimes`.
    fn focused_offer_mimes(&self, selection: ClipboardSelection) -> Option<Option<Vec<String>>> {
        let seat = self.active_seat().ok()?;
        let mimes = match selection {
            ClipboardSelection::Clipboard => seat.selection_offer.as_ref().map(|offer| {
                offer
                    .data::<OfferMimes>()
                    .map(OfferMimes::snapshot)
                    .unwrap_or_default()
            }),
            ClipboardSelection::Primary => seat.primary_offer.as_ref().map(|offer| {
                offer
                    .data::<OfferMimes>()
                    .map(OfferMimes::snapshot)
                    .unwrap_or_default()
            }),
        };
        Some(mimes)
    }

    fn ensure_seat_devices(&mut self, seat_id: &ObjectId) {
        let Some(entry) = self.seats.get_mut(seat_id) else {
            return;
        };
        if !entry.has_keyboard_capability {
            return;
        }
        if entry.data_device.is_none()
            && let Some(mgr) = &self.data_device_manager
        {
            entry.data_device = Some(mgr.get_data_device(&entry.seat, &self.qh, seat_id.clone()));
        }
        if entry.primary_device.is_none()
            && let Some(mgr) = &self.primary_manager
        {
            entry.primary_device = Some(mgr.get_device(&entry.seat, &self.qh, seat_id.clone()));
        }
    }

    fn active_seat(&self) -> Result<&SeatEntry, TextRead> {
        if let Some(latest) = &self.latest_seat
            && let Some(seat) = self.seats.get(latest)
            && seat.focus.has_focus
        {
            return Ok(seat);
        }
        if let Some(seat) = self.seats.values().find(|seat| seat.focus.has_focus) {
            return Ok(seat);
        }
        Err(TextRead::NotObservable)
    }

    fn queue_sync(&mut self, pending: PendingSync) {
        let id = self.next_sync_id;
        self.next_sync_id = self.next_sync_id.wrapping_add(1).max(1);
        self.pending_syncs.insert(id, pending);
        let _callback = self.connection.display().sync(&self.qh, SyncToken(id));
    }

    fn push_clipboard_source(&mut self, source: wl_data_source::WlDataSource) {
        self.clipboard_sources.push(source, |evicted| {
            evicted.destroy();
        });
    }

    fn push_primary_source(
        &mut self,
        source: zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
    ) {
        self.primary_sources.push(source, |evicted| {
            evicted.destroy();
        });
    }

    fn reconcile_store_sync(&mut self, selection: ClipboardSelection, candidate_id: &ObjectId) {
        let offer_mimes = self.focused_offer_mimes(selection);
        let offer_slice = offer_mimes.as_ref().map(|opt| opt.as_deref());
        match selection {
            ClipboardSelection::Clipboard => {
                self.clipboard_sources.reconcile_store_sync(
                    |source| source.id() == *candidate_id,
                    offer_slice,
                    |source| source.data::<SourceText>().map(|d| d.marker_mime.as_str()),
                    |rejected| rejected.destroy(),
                );
            }
            ClipboardSelection::Primary => {
                self.primary_sources.reconcile_store_sync(
                    |source| source.id() == *candidate_id,
                    offer_slice,
                    |source| source.data::<SourceText>().map(|d| d.marker_mime.as_str()),
                    |rejected| rejected.destroy(),
                );
            }
        }
    }

    /// Return our own plain text when the compositor's live selection offer on
    /// the focused seat advertises one of our sources' private marker MIMEs
    /// (`lisp/term/neo-win.el` pairs this with the stored Lisp string to
    /// preserve text properties and `eq` identity).
    ///
    /// Checking the compositor's live offer marker proves this source is the
    /// active selection rather than a silently rejected `set_selection`.
    fn owned_local_text(&self, selection: ClipboardSelection) -> Option<String> {
        let offer_mimes = self.focused_offer_mimes(selection)??;
        match selection {
            ClipboardSelection::Clipboard => self
                .clipboard_sources
                .find_by_marker(&offer_mimes, |source| {
                    source.data::<SourceText>().map(|d| d.marker_mime.as_str())
                })
                .and_then(|source| source.data::<SourceText>())
                .map(|data| data.text.as_ref().to_owned()),
            ClipboardSelection::Primary => self
                .primary_sources
                .find_by_marker(&offer_mimes, |source| {
                    source.data::<SourceText>().map(|d| d.marker_mime.as_str())
                })
                .and_then(|source| source.data::<SourceText>())
                .map(|data| data.text.as_ref().to_owned()),
        }
    }

    fn handle_store(
        &mut self,
        selection: ClipboardSelection,
        text: Option<String>,
        reply: Sender<Result<(), String>>,
    ) {
        let Ok(seat) = self.active_seat() else {
            if text.is_none() {
                self.destroy_sources(selection);
            }
            // Wayland forbids claiming a selection without seat focus. Match
            // previous non-erroring behaviour when unfocused so startup or
            // background Lisp kills do not signal.
            let _ = reply.send(Ok(()));
            return;
        };
        let serial = seat.focus.latest_serial;
        let seat_id = seat.seat.id();

        match (selection, text) {
            (ClipboardSelection::Clipboard, Some(text)) => {
                let Some(mgr) = self.data_device_manager.clone() else {
                    let _ = reply.send(Err(
                        "Wayland compositor does not advertise wl_data_device_manager".to_owned(),
                    ));
                    return;
                };
                let Some(device) = self
                    .seats
                    .get(&seat_id)
                    .and_then(|seat| seat.data_device.clone())
                else {
                    let _ = reply.send(Err("Wayland seat has no wl_data_device".to_owned()));
                    return;
                };
                let text: Arc<str> = Arc::from(text);
                let marker_mime = self.next_marker_mime();
                let source = mgr.create_data_source(
                    &self.qh,
                    SourceText {
                        text,
                        marker_mime: marker_mime.clone(),
                    },
                );
                for mime in TextMime::ALL {
                    source.offer(mime.as_str().to_owned());
                }
                source.offer(marker_mime);
                let candidate_id = source.id();
                device.set_selection(Some(&source), serial);
                self.push_clipboard_source(source);
                self.queue_sync(PendingSync::Store {
                    selection: ClipboardSelection::Clipboard,
                    candidate_id: Some(candidate_id),
                    reply,
                    deadline: Instant::now() + TRANSFER_IDLE_TIMEOUT,
                });
            }
            (ClipboardSelection::Clipboard, None) => {
                if let Some(device) = self
                    .seats
                    .get(&seat_id)
                    .and_then(|seat| seat.data_device.as_ref())
                {
                    device.set_selection(None, serial);
                }
                self.destroy_sources(ClipboardSelection::Clipboard);
                self.queue_sync(PendingSync::Store {
                    selection: ClipboardSelection::Clipboard,
                    candidate_id: None,
                    reply,
                    deadline: Instant::now() + TRANSFER_IDLE_TIMEOUT,
                });
            }
            (ClipboardSelection::Primary, Some(text)) => {
                let Some(mgr) = self.primary_manager.clone() else {
                    let _ = reply.send(Err(
                        "Wayland compositor does not advertise zwp_primary_selection_device_manager_v1"
                            .to_owned(),
                    ));
                    return;
                };
                let Some(device) = self
                    .seats
                    .get(&seat_id)
                    .and_then(|seat| seat.primary_device.clone())
                else {
                    let _ = reply.send(Err(
                        "Wayland seat has no primary-selection device".to_owned()
                    ));
                    return;
                };
                let text: Arc<str> = Arc::from(text);
                let marker_mime = self.next_marker_mime();
                let source = mgr.create_source(
                    &self.qh,
                    SourceText {
                        text,
                        marker_mime: marker_mime.clone(),
                    },
                );
                for mime in TextMime::ALL {
                    source.offer(mime.as_str().to_owned());
                }
                source.offer(marker_mime);
                let candidate_id = source.id();
                device.set_selection(Some(&source), serial);
                self.push_primary_source(source);
                self.queue_sync(PendingSync::Store {
                    selection: ClipboardSelection::Primary,
                    candidate_id: Some(candidate_id),
                    reply,
                    deadline: Instant::now() + TRANSFER_IDLE_TIMEOUT,
                });
            }
            (ClipboardSelection::Primary, None) => {
                if let Some(device) = self
                    .seats
                    .get(&seat_id)
                    .and_then(|seat| seat.primary_device.as_ref())
                {
                    device.set_selection(None, serial);
                }
                self.destroy_sources(ClipboardSelection::Primary);
                self.queue_sync(PendingSync::Store {
                    selection: ClipboardSelection::Primary,
                    candidate_id: None,
                    reply,
                    deadline: Instant::now() + TRANSFER_IDLE_TIMEOUT,
                });
            }
        }
    }

    fn destroy_sources(&mut self, selection: ClipboardSelection) {
        match selection {
            ClipboardSelection::Clipboard => {
                self.clipboard_sources.drain_all(|source| source.destroy());
            }
            ClipboardSelection::Primary => {
                self.primary_sources.drain_all(|source| source.destroy());
            }
        }
    }

    fn start_load(
        &mut self,
        selection: ClipboardSelection,
        focused: Option<ClipboardOffer>,
        reply: Sender<Result<TextRead, String>>,
    ) {
        // Because `Load` ran a `wl_display.sync` round-trip first, any
        // compositor `cancelled` event for a selection taken by another client
        // has already been dispatched.  If our own source is still live, serve
        // its verbatim text locally without a pipe transfer.
        if let Some(local) = self.owned_local_text(selection) {
            let _ = reply.send(Ok(TextRead::Text(SelectionValue::Decoded(local))));
            return;
        }

        let seat = match self.active_seat() {
            Ok(seat) => seat,
            Err(absence) => {
                let _ = reply.send(Ok(absence));
                return;
            }
        };

        let (reader, mime) = match selection {
            ClipboardSelection::Clipboard => {
                if self.data_device_manager.is_none() || seat.data_device.is_none() {
                    let _ = reply.send(Err("Wayland CLIPBOARD is not supported".to_owned()));
                    return;
                }
                // A focused snapshot is read with `ClipboardOffer::receive`.
                // That call blocks this worker until the bound. It flushes
                // Winit's connection and does not dispatch this queue.
                // `Ok([])` is an empty selection. `TimedOut`, `Exceeded`, and
                // `Io` are failures. Only `Retired` falls back, once, onto a
                // different offer via `send_request`.
                let (offer, mimes) = match seat.clipboard_offer(focused) {
                    None => {
                        let _ = reply.send(Ok(TextRead::NoSelection));
                        return;
                    }
                    Some(ClipboardRead::Secondary(offer, mimes)) => (offer, mimes),
                    Some(ClipboardRead::Focused(snapshot)) => {
                        let Some(mime) = TextMime::choose(snapshot.mime_types()) else {
                            let _ = reply.send(Ok(TextRead::TargetUnavailable));
                            return;
                        };
                        let bound = ClipboardReceiveBound {
                            max_bytes: MAX_SELECTION_BYTES,
                            idle: TRANSFER_IDLE_TIMEOUT,
                            total: MAX_TRANSFER_DURATION,
                        };
                        match snapshot.receive(mime.as_str(), bound) {
                            Ok(bytes) => {
                                let _ =
                                    reply.send(Ok(TextRead::Text(mime.into_foreign_value(bytes))));
                                return;
                            }
                            Err(ClipboardReceiveError::Retired) => {
                                let Some(ClipboardRead::Secondary(offer, mimes)) =
                                    seat.clipboard_offer(None)
                                else {
                                    let _ = reply.send(Ok(TextRead::NoSelection));
                                    return;
                                };
                                // The same id is already dead. A second request
                                // on it would not be a different device.
                                if offer.id() == snapshot.offer_id() {
                                    let _ = reply.send(Ok(TextRead::NotObservable));
                                    return;
                                }
                                (offer, mimes)
                            }
                            Err(ClipboardReceiveError::TimedOut) => {
                                let _ = reply
                                    .send(Err("Wayland clipboard transfer timed out".to_owned()));
                                return;
                            }
                            Err(ClipboardReceiveError::Exceeded) => {
                                let _ = reply.send(Err(
                                    "Wayland clipboard transfer exceeded size limit".to_owned(),
                                ));
                                return;
                            }
                            Err(ClipboardReceiveError::Io(err)) => {
                                let _ =
                                    reply.send(Err(format!("Wayland clipboard receive: {err}")));
                                return;
                            }
                            Err(err) => {
                                let _ =
                                    reply.send(Err(format!("Wayland clipboard receive: {err}")));
                                return;
                            }
                        }
                    }
                };
                let Some(mime) = TextMime::choose(&mimes) else {
                    let _ = reply.send(Ok(TextRead::TargetUnavailable));
                    return;
                };
                let (reader, writer) = match std::io::pipe() {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = reply.send(Err(format!("Wayland clipboard pipe: {err}")));
                        return;
                    }
                };
                let mime = match seat.receive_secondary(&offer, mime, writer.as_fd()) {
                    Ok(mime) => mime,
                    Err(absence) => {
                        let _ = reply.send(Ok(absence));
                        return;
                    }
                };
                // Only the selection owner may hold the write end, or EOF never arrives.
                drop(writer);
                (reader, mime)
            }
            ClipboardSelection::Primary => {
                if self.primary_manager.is_none() || seat.primary_device.is_none() {
                    let _ = reply.send(Err("Wayland PRIMARY is not supported".to_owned()));
                    return;
                }
                let Some(offer) = &seat.primary_offer else {
                    let _ = reply.send(Ok(TextRead::NoSelection));
                    return;
                };
                let mimes = offer
                    .data::<OfferMimes>()
                    .map(OfferMimes::snapshot)
                    .unwrap_or_default();
                let Some(mime) = TextMime::choose(&mimes) else {
                    let _ = reply.send(Ok(TextRead::TargetUnavailable));
                    return;
                };
                let (reader, writer) = match std::io::pipe() {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = reply.send(Err(format!("Wayland primary-selection pipe: {err}")));
                        return;
                    }
                };
                offer.receive(mime.as_str().to_owned(), writer.as_fd());
                drop(writer);
                (reader, mime)
            }
        };

        if let Err(err) = set_non_blocking(reader.as_fd()) {
            let _ = reply.send(Err(format!("Wayland clipboard nonblocking read: {err}")));
            return;
        }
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

    /// Wayland selection ownership classification.
    ///
    /// When a focused seat has a live selection offer, match its advertised
    /// MIMEs against our sources' private per-source marker MIMEs so a silently
    /// rejected `set_selection` (even a first store with no earlier source) can
    /// never be mistaken for `ThisProcess`.  When unfocused, fall back to
    /// `Unknown` unless a live uncancelled source exists.
    fn current_owner(&self, selection: ClipboardSelection) -> SelectionOwner {
        if let Some(offer_opt) = self.focused_offer_mimes(selection) {
            return match offer_opt {
                None => SelectionOwner::None,
                Some(mimes) => {
                    let is_ours = match selection {
                        ClipboardSelection::Clipboard => self
                            .clipboard_sources
                            .find_by_marker(&mimes, |source| {
                                source.data::<SourceText>().map(|d| d.marker_mime.as_str())
                            })
                            .is_some(),
                        ClipboardSelection::Primary => self
                            .primary_sources
                            .find_by_marker(&mimes, |source| {
                                source.data::<SourceText>().map(|d| d.marker_mime.as_str())
                            })
                            .is_some(),
                    };
                    if is_ours {
                        SelectionOwner::ThisProcess
                    } else {
                        SelectionOwner::OtherProcess
                    }
                }
            };
        }
        let owns_source = match selection {
            ClipboardSelection::Clipboard => !self.clipboard_sources.is_empty(),
            ClipboardSelection::Primary => !self.primary_sources.is_empty(),
        };
        if owns_source {
            SelectionOwner::ThisProcess
        } else {
            SelectionOwner::Unknown
        }
    }

    fn start_write(&mut self, bytes: Arc<str>, fd: std::os::fd::OwnedFd, mime: &str) {
        if mime.parse::<TextMime>().is_err() {
            return;
        }
        if bytes.is_empty() {
            // Drop `fd` immediately so the requestor receives EOF for "".
            return;
        }
        let writer = File::from(fd);
        if set_non_blocking(writer.as_fd()).is_err() {
            return;
        }
        let now = Instant::now();
        self.active_writes.push(WriteTransfer {
            writer,
            bytes,
            written: 0,
            idle_deadline: now + TRANSFER_IDLE_TIMEOUT,
            hard_deadline: now + MAX_TRANSFER_DURATION,
        });
    }

    fn earliest_deadline(&self) -> Option<Instant> {
        self.active_reads
            .iter()
            .map(ReadTransfer::effective_deadline)
            .chain(
                self.active_writes
                    .iter()
                    .map(WriteTransfer::effective_deadline),
            )
            .chain(self.pending_syncs.values().map(PendingSync::deadline))
            .min()
    }

    fn expire_timed_out_syncs(&mut self, now: Instant) {
        let expired_ids: Vec<u64> = self
            .pending_syncs
            .iter()
            .filter_map(|(id, sync)| (sync.deadline() <= now).then_some(*id))
            .collect();
        for id in expired_ids {
            if let Some(sync) = self.pending_syncs.remove(&id) {
                sync.fail("Wayland clipboard sync timed out");
            }
        }
    }

    fn shutdown_cleanup(&mut self, reason: &str) {
        for (_, sync) in self.pending_syncs.drain() {
            sync.fail(reason);
        }
        for mut read in self.active_reads.drain(..) {
            if let Some(reply) = read.reply.take() {
                let _ = reply.send(Err(reason.to_owned()));
            }
        }
        self.active_writes.clear();
        self.destroy_sources(ClipboardSelection::Clipboard);
        self.destroy_sources(ClipboardSelection::Primary);
        for (_, mut seat) in self.seats.drain() {
            seat.destroy_all();
        }
        if let Some(mgr) = self.primary_manager.take() {
            mgr.destroy();
        }
        self.data_device_manager = None;
        let _ = self.connection.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WorkerState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if interface == wl_data_device_manager::WlDataDeviceManager::interface().name
                    && state.data_device_manager.is_none()
                {
                    let mgr = registry.bind::<wl_data_device_manager::WlDataDeviceManager, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    );
                    state.data_device_manager = Some(mgr);
                    let seat_ids: Vec<ObjectId> = state.seats.keys().cloned().collect();
                    for seat_id in seat_ids {
                        state.ensure_seat_devices(&seat_id);
                    }
                } else if interface
                    == zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1::interface()
                        .name
                    && state.primary_manager.is_none()
                {
                    let mgr = registry.bind::<
                        zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
                        _,
                        _,
                    >(name, version.min(1), qh, ());
                    state.primary_manager = Some(mgr);
                    let seat_ids: Vec<ObjectId> = state.seats.keys().cloned().collect();
                    for seat_id in seat_ids {
                        state.ensure_seat_devices(&seat_id);
                    }
                } else if interface == wl_seat::WlSeat::interface().name {
                    let seat = registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(5), qh, ());
                    let seat_id = seat.id();
                    state.seats.insert(seat_id, SeatEntry::new(name, seat));
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                let removed_id = state
                    .seats
                    .iter()
                    .find_map(|(id, entry)| (entry.global_name == name).then(|| id.clone()));
                if let Some(seat_id) = removed_id {
                    if let Some(mut seat) = state.seats.remove(&seat_id) {
                        seat.destroy_all();
                    }
                    if state.latest_seat.as_ref() == Some(&seat_id) {
                        state.latest_seat = None;
                    }
                }
            }
            _ => {}
        }
    }
}

delegate_noop!(WorkerState: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(
    WorkerState: ignore zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1
);

impl Dispatch<wl_callback::WlCallback, SyncToken> for WorkerState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        token: &SyncToken,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event
            && let Some(pending) = state.pending_syncs.remove(&token.0)
        {
            match pending {
                PendingSync::Store {
                    selection,
                    candidate_id,
                    reply,
                    ..
                } => {
                    if let Some(candidate_id) = candidate_id {
                        state.reconcile_store_sync(selection, &candidate_id);
                    }
                    let _ = reply.send(Ok(()));
                }
                PendingSync::Load {
                    selection,
                    focused,
                    reply,
                    ..
                } => {
                    state.start_load(selection, focused, reply);
                }
                PendingSync::Owner {
                    selection, reply, ..
                } => {
                    let _ = reply.send(Ok(state.current_owner(selection)));
                }
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WorkerState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        else {
            return;
        };
        let seat_id = seat.id();
        let Some(entry) = state.seats.get_mut(&seat_id) else {
            return;
        };
        if caps.contains(wl_seat::Capability::Keyboard) {
            entry.has_keyboard_capability = true;
            if entry.keyboard.is_none() {
                entry.keyboard = Some(entry.seat.get_keyboard(qh, seat_id.clone()));
            }
            state.ensure_seat_devices(&seat_id);
        } else {
            entry.release_keyboard_resources();
        }
        if let Some(entry) = state.seats.get_mut(&seat_id) {
            if caps.contains(wl_seat::Capability::Pointer) {
                if entry.pointer.is_none() {
                    entry.pointer = Some(entry.seat.get_pointer(qh, seat_id.clone()));
                }
            } else {
                entry.release_pointer();
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ObjectId> for WorkerState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        seat_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state.seats.get_mut(seat_id) else {
            return;
        };
        match event {
            wl_keyboard::Event::Enter { serial, .. } => {
                seat.focus.on_keyboard_enter(serial);
                state.latest_seat = Some(seat_id.clone());
            }
            wl_keyboard::Event::Leave { .. } => {
                seat.focus.on_keyboard_leave();
            }
            wl_keyboard::Event::Key { serial, .. }
            | wl_keyboard::Event::Modifiers { serial, .. } => {
                seat.focus.on_input_serial(serial);
                state.latest_seat = Some(seat_id.clone());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ObjectId> for WorkerState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        seat_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state.seats.get_mut(seat_id) else {
            return;
        };
        match event {
            wl_pointer::Event::Button { serial, .. } | wl_pointer::Event::Enter { serial, .. } => {
                seat.focus.on_input_serial(serial);
                state.latest_seat = Some(seat_id.clone());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ObjectId> for WorkerState {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        seat_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state.seats.get_mut(seat_id) else {
            return;
        };
        match event {
            wl_data_device::Event::DataOffer { id } => {
                seat.pending_data_offers.push(id);
            }
            wl_data_device::Event::Enter { id, .. } => {
                if let Some(old) = seat.drag_offer.take() {
                    old.destroy();
                }
                if let Some(offer) = id {
                    seat.pending_data_offers.retain(|pending| pending != &offer);
                    seat.drag_offer = Some(offer);
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(old) = seat.drag_offer.take() {
                    old.destroy();
                }
            }
            wl_data_device::Event::Selection { id } => {
                if let Some(old) = seat.selection_offer.take() {
                    old.destroy();
                }
                if let Some(offer) = id {
                    seat.pending_data_offers.retain(|pending| pending != &offer);
                    seat.selection_offer = Some(offer);
                }
            }
            _ => {}
        }
    }

    event_created_child!(WorkerState, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, OfferMimes::default()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, OfferMimes> for WorkerState {
    fn event(
        _: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        mimes: &OfferMimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            mimes.push(mime_type);
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, SourceText> for WorkerState {
    fn event(
        state: &mut Self,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        data: &SourceText,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                state.start_write(Arc::clone(&data.text), fd, &mime_type);
            }
            wl_data_source::Event::Cancelled => {
                state.clipboard_sources.on_cancelled(source);
                source.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, ObjectId>
    for WorkerState
{
    fn event(
        state: &mut Self,
        _: &zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        seat_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state.seats.get_mut(seat_id) else {
            return;
        };
        match event {
            zwp_primary_selection_device_v1::Event::DataOffer { offer } => {
                seat.pending_primary_offers.push(offer);
            }
            zwp_primary_selection_device_v1::Event::Selection { id } => {
                if let Some(old) = seat.primary_offer.take() {
                    old.destroy();
                }
                if let Some(offer) = id {
                    seat.pending_primary_offers
                        .retain(|pending| pending != &offer);
                    seat.primary_offer = Some(offer);
                }
            }
            _ => {}
        }
    }

    event_created_child!(
        WorkerState,
        zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        [
            zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE =>
                (zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, OfferMimes::default()),
        ]
    );
}

impl Dispatch<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, OfferMimes>
    for WorkerState
{
    fn event(
        _: &mut Self,
        _: &zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        mimes: &OfferMimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
            mimes.push(mime_type);
        }
    }
}

impl Dispatch<zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1, SourceText>
    for WorkerState
{
    fn event(
        state: &mut Self,
        source: &zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        data: &SourceText,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_source_v1::Event::Send { mime_type, fd } => {
                state.start_write(Arc::clone(&data.text), fd, &mime_type);
            }
            zwp_primary_selection_source_v1::Event::Cancelled => {
                state.primary_sources.on_cancelled(source);
                source.destroy();
            }
            _ => {}
        }
    }
}

fn set_non_blocking(fd: BorrowedFd<'_>) -> Result<(), String> {
    let flags = fcntl_getfl(fd).map_err(|err| err.to_string())?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK).map_err(|err| err.to_string())
}

fn drain_wake_pipe(wake_rx: &mut PipeReader) {
    let mut buf = [0_u8; 64];
    loop {
        match wake_rx.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(err) if err.kind() == ErrorKind::WouldBlock => break,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn pump_read(transfer: &mut ReadTransfer, now: Instant) -> TransferStep {
    let mut chunk = [0_u8; 8192];
    let mut read_this_turn = 0usize;
    loop {
        if now >= transfer.hard_deadline {
            if let Some(reply) = transfer.reply.take() {
                let _ = reply.send(Err("Wayland clipboard transfer timed out".to_owned()));
            }
            return TransferStep::Finished;
        }
        if read_this_turn >= MAX_PUMP_BYTES_PER_TURN {
            // Yield back to the poll loop so `Command::Exit`, concurrent
            // writes, and other requests are not starved by a streaming owner.
            return TransferStep::Pending;
        }
        match transfer.reader.read(&mut chunk) {
            Ok(0) => {
                let bytes = std::mem::take(&mut transfer.bytes);
                let value = transfer.mime.into_foreign_value(bytes);
                if let Some(reply) = transfer.reply.take() {
                    let _ = reply.send(Ok(TextRead::Text(value)));
                }
                return TransferStep::Finished;
            }
            Ok(n) => {
                if transfer.bytes.len().saturating_add(n) > MAX_SELECTION_BYTES {
                    if let Some(reply) = transfer.reply.take() {
                        let _ = reply.send(Err(
                            "Wayland clipboard transfer exceeded size limit".to_owned()
                        ));
                    }
                    return TransferStep::Finished;
                }
                transfer.bytes.extend_from_slice(&chunk[..n]);
                read_this_turn += n;
                transfer.idle_deadline = now + TRANSFER_IDLE_TIMEOUT;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                if now >= transfer.effective_deadline() {
                    if let Some(reply) = transfer.reply.take() {
                        let _ = reply.send(Err("Wayland clipboard transfer timed out".to_owned()));
                    }
                    return TransferStep::Finished;
                }
                return TransferStep::Pending;
            }
            Err(err) => {
                if let Some(reply) = transfer.reply.take() {
                    let _ = reply.send(Err(format!("Wayland clipboard read: {err}")));
                }
                return TransferStep::Finished;
            }
        }
    }
}

/// Write queued selection bytes to a Wayland requestor pipe.
///
/// Process invariant: `SIGPIPE` is `SIG_IGN` process-wide (both Rust's runtime
/// default and `crates/neomacs/src/zygote.rs:421, 434`), so a peer closing its
/// read end surfaces cleanly as `ErrorKind::BrokenPipe` rather than terminating
/// Neomacs.  Pipes cannot use `MSG_NOSIGNAL`.
fn pump_write(transfer: &mut WriteTransfer, now: Instant) -> TransferStep {
    let bytes = transfer.bytes.as_bytes();
    let mut written_this_turn = 0usize;
    loop {
        if transfer.written >= bytes.len() {
            return TransferStep::Finished;
        }
        if now >= transfer.hard_deadline {
            return TransferStep::Finished;
        }
        if written_this_turn >= MAX_PUMP_BYTES_PER_TURN {
            return TransferStep::Pending;
        }
        match transfer.writer.write(&bytes[transfer.written..]) {
            Ok(0) => return TransferStep::Finished,
            Ok(n) => {
                transfer.written += n;
                written_this_turn += n;
                transfer.idle_deadline = now + TRANSFER_IDLE_TIMEOUT;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                if now >= transfer.effective_deadline() {
                    return TransferStep::Finished;
                }
                return TransferStep::Pending;
            }
            Err(_) => return TransferStep::Finished,
        }
    }
}

fn flush_queue(queue: &EventQueue<WorkerState>) -> Result<(), String> {
    match queue.flush() {
        Ok(()) => Ok(()),
        Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => Ok(()),
        Err(err) => Err(format!("Wayland clipboard flush: {err}")),
    }
}

fn dispatch_all_pending(
    queue: &mut EventQueue<WorkerState>,
    state: &mut WorkerState,
) -> Result<(), String> {
    loop {
        match queue.dispatch_pending(state) {
            Ok(0) => return Ok(()),
            Ok(_) => continue,
            Err(DispatchError::Backend(WaylandError::Io(err)))
                if err.kind() == ErrorKind::WouldBlock =>
            {
                return Ok(());
            }
            Err(err) => return Err(format!("Wayland clipboard dispatch: {err}")),
        }
    }
}

fn run_worker(connection: Connection, commands: Receiver<WorkerCommand>, mut wake_rx: PipeReader) {
    let mut queue: EventQueue<WorkerState> = connection.new_event_queue();
    let qh = queue.handle();
    let mut state = WorkerState::new(connection.clone(), qh.clone());

    let _registry = connection.display().get_registry(&qh, ());
    // Roundtrip twice so initial globals and initial wl_seat capabilities
    // (keyboard + data_device + primary_device) are bound before handling
    // requests.
    if queue.roundtrip(&mut state).is_err() || queue.roundtrip(&mut state).is_err() {
        state.shutdown_cleanup("Wayland clipboard initialization failed");
        return;
    }

    let mut exit_reason = "Wayland clipboard worker stopped".to_owned();

    loop {
        drain_wake_pipe(&mut wake_rx);
        loop {
            match commands.try_recv() {
                Ok(WorkerCommand::Store {
                    selection,
                    text,
                    reply,
                }) => state.handle_store(selection, text, reply),
                Ok(WorkerCommand::Load {
                    selection,
                    focused,
                    reply,
                }) => {
                    state.queue_sync(PendingSync::Load {
                        selection,
                        focused,
                        reply,
                        deadline: Instant::now() + TRANSFER_IDLE_TIMEOUT,
                    });
                }
                Ok(WorkerCommand::Owner { selection, reply }) => {
                    state.queue_sync(PendingSync::Owner {
                        selection,
                        reply,
                        deadline: Instant::now() + TRANSFER_IDLE_TIMEOUT,
                    });
                }
                Ok(WorkerCommand::Exit) => {
                    state.exit = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    state.exit = true;
                    break;
                }
            }
        }
        if state.exit {
            break;
        }

        if let Err(err) = dispatch_all_pending(&mut queue, &mut state) {
            exit_reason = err;
            break;
        }

        let now = Instant::now();
        state.expire_timed_out_syncs(now);
        state
            .active_reads
            .retain_mut(|read| pump_read(read, now) == TransferStep::Pending);
        state
            .active_writes
            .retain_mut(|write| pump_write(write, now) == TransferStep::Pending);

        if let Err(err) = flush_queue(&queue) {
            exit_reason = err;
            break;
        }

        let Some(guard) = queue.prepare_read() else {
            continue;
        };

        let timeout = state.earliest_deadline().map(|deadline| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            Timespec::try_from(remaining).unwrap_or(Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            })
        });

        let conn_ready = {
            let conn_fd = guard.connection_fd();
            let mut pollfds =
                Vec::with_capacity(2 + state.active_reads.len() + state.active_writes.len());
            pollfds.push(PollFd::new(&conn_fd, PollFlags::IN));
            pollfds.push(PollFd::new(&wake_rx, PollFlags::IN));
            for read in &state.active_reads {
                pollfds.push(PollFd::new(&read.reader, PollFlags::IN));
            }
            for write in &state.active_writes {
                pollfds.push(PollFd::new(&write.writer, PollFlags::OUT));
            }
            match poll(&mut pollfds, timeout.as_ref()) {
                Ok(_) => pollfds[0]
                    .revents()
                    .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP),
                Err(rustix::io::Errno::INTR) => false,
                Err(err) => {
                    drop(guard);
                    exit_reason = format!("Wayland clipboard poll: {err}");
                    break;
                }
            }
        };

        if conn_ready {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(err)) if err.kind() == ErrorKind::WouldBlock => {}
                Err(err) => {
                    exit_reason = format!("Wayland clipboard socket read: {err}");
                    break;
                }
            }
        } else {
            drop(guard);
        }
    }

    state.shutdown_cleanup(&exit_reason);
}

/// Handle to the dedicated native Wayland clipboard protocol worker.
pub(super) struct WaylandClipboardClient {
    commands: Sender<WorkerCommand>,
    wake_tx: Mutex<PipeWriter>,
    worker: Option<JoinHandle<()>>,
}

impl WaylandClipboardClient {
    /// Start the Wayland clipboard worker on the shared foreign `wl_display`.
    ///
    /// # Safety
    ///
    /// `display` must be a valid `*mut wl_display` that remains alive until
    /// after this client is dropped.
    pub(super) unsafe fn new(display: *mut c_void) -> Result<Self, String> {
        // SAFETY: guaranteed by caller. A foreign backend never disconnects the
        // display it borrows.
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let connection = Connection::from_backend(backend);

        let (wake_rx, wake_tx) =
            std::io::pipe().map_err(|err| format!("Wayland clipboard wakeup pipe: {err}"))?;
        set_non_blocking(wake_rx.as_fd())?;
        set_non_blocking(wake_tx.as_fd())?;

        let (commands, rx) = crossbeam_channel::unbounded();
        let worker = std::thread::Builder::new()
            .name("neomacs-wl-clipboard".to_owned())
            .spawn(move || run_worker(connection, rx, wake_rx))
            .map_err(|err| format!("failed to start Wayland clipboard worker: {err}"))?;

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

    pub(super) fn set_text(
        &self,
        selection: ClipboardSelection,
        text: Option<&str>,
    ) -> Result<(), String> {
        let (reply, rx) = crossbeam_channel::bounded(1);
        self.commands
            .send(WorkerCommand::Store {
                selection,
                text: text.map(str::to_owned),
                reply,
            })
            .map_err(|_| "Wayland clipboard worker is unavailable".to_owned())?;
        self.wake();
        rx.recv()
            .map_err(|_| "Wayland clipboard worker stopped".to_owned())?
    }

    pub(super) fn text(
        &self,
        selection: ClipboardSelection,
        focused: Option<ClipboardOffer>,
    ) -> Result<TextRead, String> {
        let (reply, rx) = crossbeam_channel::bounded(1);
        self.commands
            .send(WorkerCommand::Load {
                selection,
                focused,
                reply,
            })
            .map_err(|_| "Wayland clipboard worker is unavailable".to_owned())?;
        self.wake();
        rx.recv()
            .map_err(|_| "Wayland clipboard worker stopped".to_owned())?
    }

    pub(super) fn owner(&self, selection: ClipboardSelection) -> Result<SelectionOwner, String> {
        let (reply, rx) = crossbeam_channel::bounded(1);
        self.commands
            .send(WorkerCommand::Owner { selection, reply })
            .map_err(|_| "Wayland clipboard worker is unavailable".to_owned())?;
        self.wake();
        rx.recv()
            .map_err(|_| "Wayland clipboard worker stopped".to_owned())?
    }
}

impl Drop for WaylandClipboardClient {
    fn drop(&mut self) {
        let _ = self.commands.send(WorkerCommand::Exit);
        self.wake();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
#[path = "tests/wayland_clipboard_test.rs"]
mod tests;
