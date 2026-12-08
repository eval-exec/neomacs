//! Native Linux X11 selection owner and requestor built on
//! `x11rb::rust_connection::RustConnection`.
//!
//! Symmetric with [`super::wayland_clipboard`] and aligned with GNU Emacs 31.1
//! (`src/xselect.c` at `a360712c9d272d950d8d8255ef74570f7e90b7d9`) and ICCCM §2:
//!
//! * opens a dedicated `RustConnection` and a single unmapped `InputOnly`
//!   owner/requestor window (zero `unsafe`, zero shared Xlib locks, zero
//!   process-global `XSetErrorHandler`);
//! * acquires real X11 server timestamps via a zero-length `ChangeProperty`
//!   `PropertyNotify` (ICCCM §2.1) so `SelectionClear` and `SelectionRequest`
//!   timestamp ordering is exact (`src/xselect.c:1162-1164, 1342-1344`);
//! * serves own `CLIPBOARD` and `PRIMARY` reads locally as verbatim
//!   `SelectionValue::Decoded` (confirming `GetSelectionOwner == owner_win` on
//!   the same connection), and returns foreign 8-bit selections as raw unibyte
//!   wire bytes tagged with `ForeignSelectionEncoding` according to the actual
//!   reply type atom (`UTF8_STRING` vs `STRING`, `src/xselect.c:2169-2177`);
//! * classifies ownership directly from `GetSelectionOwner`
//!   (`ThisProcess` / `OtherProcess` / `None`), closing the `Unknown` gap on
//!   X11 `PRIMARY` (`deactivate-mark` republishing);
//! * multiplexes incoming `SelectionRequest` / `SelectionClear` events and
//!   inbound foreign reads in one `poll(2)` loop with bounded timeouts
//!   (3 s inactivity, 4.5 s hard cap under Lisp's 5 s `CLIPBOARD_REPLY_TIMEOUT`)
//!   and a 64 MiB payload cap, so self-requests never deadlock and stalled
//!   foreign owners cannot wedge the worker or display shutdown.

#![allow(dead_code)]

use super::text_policy::TextRead;
use crate::thread_comm::ClipboardSelection;

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use neomacs_display_protocol::{SelectionOwner, SelectionValue};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use x11rb::CURRENT_TIME;
use x11rb::NONE;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, PropertyNotifyEvent,
    SELECTION_NOTIFY_EVENT, SelectionClearEvent, SelectionNotifyEvent, SelectionRequestEvent,
    Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Inactivity timeout for an X11 selection read or timestamp round-trip.
const TRANSFER_IDLE_TIMEOUT: Duration = Duration::from_secs(3);

/// Hard wall-clock cap on a single foreign selection read, slightly under the
/// Lisp side's 5 s `CLIPBOARD_REPLY_TIMEOUT` (`crates/neomacs/src/main.rs`) so
/// a stalled or trickling foreign owner returns a deterministic worker error
/// before the caller times out.
const MAX_TRANSFER_DURATION: Duration = Duration::from_millis(4_500);

/// Hard size cap on a single incoming foreign selection (64 MiB).
const MAX_SELECTION_BYTES: usize = 64 * 1024 * 1024;

/// Maximum 32-bit words requested per `GetProperty` call (1 MiB chunks).
const GET_PROPERTY_LONG_LENGTH: u32 = 256 * 1024;

/// Wakeup byte written to the worker's self-pipe when a command is queued.
const WAKE_BYTE: [u8; 1] = [1];

/// X11 32-bit modular timestamp ordering (`a` strictly precedes `b`).
///
/// X11 timestamps are millisecond counters that wrap every ~49.7 days.
/// Signed 32-bit difference handles wraparound cleanly while agreeing with
/// `a < b` for all ordinary intervals.
pub(super) const fn x11_time_before(a: u32, b: u32) -> bool {
    (b.wrapping_sub(a) as i32) > 0
}

/// Encode UTF-8 text into ISO-8859-1 bytes for legacy X11 `STRING` target
/// requests (code points `<= 0xFF` map directly; higher scalars map to `?`).
pub(super) fn encode_latin1_bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|ch| u8::try_from(ch as u32).unwrap_or(b'?'))
        .collect()
}

/// One locally owned X11 selection entry with the real X11 server timestamp
/// recorded when `SetSelectionOwner` succeeded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OwnedEntry {
    pub(super) text: Arc<str>,
    pub(super) acquired_time: u32,
}

/// Pure ownership table implementing GNU `src/xselect.c` + ICCCM §2 timestamp
/// guards for `SelectionClear` and `SelectionRequest`.
#[derive(Default, Debug)]
pub(super) struct OwnedSelectionTable {
    entries: HashMap<ClipboardSelection, OwnedEntry>,
}

impl OwnedSelectionTable {
    pub(super) fn record_own(
        &mut self,
        selection: ClipboardSelection,
        text: Arc<str>,
        acquired_time: u32,
    ) {
        self.entries.insert(
            selection,
            OwnedEntry {
                text,
                acquired_time,
            },
        );
    }

    pub(super) fn get(&self, selection: ClipboardSelection) -> Option<&OwnedEntry> {
        self.entries.get(&selection)
    }

    pub(super) fn clear_local(&mut self, selection: ClipboardSelection) -> bool {
        self.entries.remove(&selection).is_some()
    }

    /// Handle an X11 `SelectionClear` event with server timestamp `clear_time`.
    ///
    /// Mirrors GNU `x_handle_selection_clear` (`src/xselect.c:1342-1344`):
    /// if `clear_time != CurrentTime` and `clear_time` precedes our recorded
    /// `acquired_time`, we already re-acquired the selection after this clear
    /// was generated, so ignore it and keep ownership.
    ///
    /// Returns `true` iff local ownership was cleared.
    pub(super) fn on_selection_clear(
        &mut self,
        selection: ClipboardSelection,
        clear_time: u32,
    ) -> bool {
        let Some(entry) = self.entries.get(&selection) else {
            return false;
        };
        if clear_time != CURRENT_TIME && x11_time_before(clear_time, entry.acquired_time) {
            return false;
        }
        self.entries.remove(&selection);
        true
    }

    /// Look up our owned selection for an incoming `SelectionRequest` at
    /// `request_time`.
    ///
    /// Mirrors GNU `x_handle_selection_request` (`src/xselect.c:1162-1164`):
    /// decline requests whose non-zero timestamp precedes our `acquired_time`.
    pub(super) fn lookup_for_request(
        &self,
        selection: ClipboardSelection,
        request_time: u32,
    ) -> Option<&OwnedEntry> {
        let entry = self.entries.get(&selection)?;
        if request_time != CURRENT_TIME && x11_time_before(request_time, entry.acquired_time) {
            return None;
        }
        Some(entry)
    }
}

/// Tag raw 8-bit foreign selection bytes according to the actual X11 property
/// type atom returned by the owner, matching GNU `selection_data_to_lisp_data`
/// (`src/xselect.c:2169-2177`).
pub(super) fn tag_foreign_bytes(
    actual_type: Atom,
    utf8_string: Atom,
    text_plain_utf8: Atom,
    bytes: Vec<u8>,
) -> SelectionValue {
    if actual_type == utf8_string || actual_type == text_plain_utf8 {
        SelectionValue::foreign_utf8(bytes)
    } else {
        SelectionValue::foreign_string(bytes)
    }
}

#[derive(Clone, Copy, Debug)]
struct X11Atoms {
    clipboard: Atom,
    primary: Atom,
    utf8_string: Atom,
    text_plain_utf8: Atom,
    text_plain: Atom,
    text: Atom,
    string: Atom,
    selection_data: Atom,
    timestamp_prop: Atom,
}

impl X11Atoms {
    fn intern(conn: &RustConnection) -> Result<Self, String> {
        let c_clipboard = conn
            .intern_atom(false, b"CLIPBOARD")
            .map_err(|err| format!("X11 intern CLIPBOARD: {err}"))?;
        let c_utf8_string = conn
            .intern_atom(false, b"UTF8_STRING")
            .map_err(|err| format!("X11 intern UTF8_STRING: {err}"))?;
        let c_text_plain_utf8 = conn
            .intern_atom(false, b"text/plain;charset=utf-8")
            .map_err(|err| format!("X11 intern text/plain;charset=utf-8: {err}"))?;
        let c_text_plain = conn
            .intern_atom(false, b"text/plain")
            .map_err(|err| format!("X11 intern text/plain: {err}"))?;
        let c_text = conn
            .intern_atom(false, b"TEXT")
            .map_err(|err| format!("X11 intern TEXT: {err}"))?;
        let c_selection_data = conn
            .intern_atom(false, b"NEOMACS_SELECTION_DATA")
            .map_err(|err| format!("X11 intern NEOMACS_SELECTION_DATA: {err}"))?;
        let c_timestamp_prop = conn
            .intern_atom(false, b"NEOMACS_SELECTION_TIMESTAMP")
            .map_err(|err| format!("X11 intern NEOMACS_SELECTION_TIMESTAMP: {err}"))?;

        Ok(Self {
            clipboard: c_clipboard
                .reply()
                .map_err(|err| format!("X11 intern CLIPBOARD reply: {err}"))?
                .atom,
            primary: AtomEnum::PRIMARY.into(),
            utf8_string: c_utf8_string
                .reply()
                .map_err(|err| format!("X11 intern UTF8_STRING reply: {err}"))?
                .atom,
            text_plain_utf8: c_text_plain_utf8
                .reply()
                .map_err(|err| format!("X11 intern text/plain;charset=utf-8 reply: {err}"))?
                .atom,
            text_plain: c_text_plain
                .reply()
                .map_err(|err| format!("X11 intern text/plain reply: {err}"))?
                .atom,
            text: c_text
                .reply()
                .map_err(|err| format!("X11 intern TEXT reply: {err}"))?
                .atom,
            string: AtomEnum::STRING.into(),
            selection_data: c_selection_data
                .reply()
                .map_err(|err| format!("X11 intern NEOMACS_SELECTION_DATA reply: {err}"))?
                .atom,
            timestamp_prop: c_timestamp_prop
                .reply()
                .map_err(|err| format!("X11 intern NEOMACS_SELECTION_TIMESTAMP reply: {err}"))?
                .atom,
        })
    }

    const fn selection_atom(&self, selection: ClipboardSelection) -> Atom {
        match selection {
            ClipboardSelection::Clipboard => self.clipboard,
            ClipboardSelection::Primary => self.primary,
        }
    }

    const fn selection_from_atom(&self, atom: Atom) -> Option<ClipboardSelection> {
        if atom == self.clipboard {
            Some(ClipboardSelection::Clipboard)
        } else if atom == self.primary {
            Some(ClipboardSelection::Primary)
        } else {
            None
        }
    }

    /// Preferred target sequence when reading a foreign text selection.
    const fn foreign_read_targets(&self) -> [Atom; 5] {
        [
            self.utf8_string,
            self.text_plain_utf8,
            self.text,
            self.string,
            self.text_plain,
        ]
    }
}

enum WorkerCommand {
    Store {
        selection: ClipboardSelection,
        text: Option<String>,
        reply: Sender<Result<(), String>>,
    },
    Load {
        selection: ClipboardSelection,
        reply: Sender<Result<TextRead, String>>,
    },
    Owner {
        selection: ClipboardSelection,
        reply: Sender<Result<SelectionOwner, String>>,
    },
    Exit,
}

struct PendingLoad {
    selection: ClipboardSelection,
    reply: Sender<Result<TextRead, String>>,
}

struct ActiveRead {
    selection_atom: Atom,
    targets: [Atom; 5],
    target_idx: usize,
    idle_deadline: Instant,
    hard_deadline: Instant,
    reply: Option<Sender<Result<TextRead, String>>>,
}

impl ActiveRead {
    fn effective_deadline(&self) -> Instant {
        self.idle_deadline.min(self.hard_deadline)
    }

    fn current_target(&self) -> Atom {
        self.targets[self.target_idx]
    }

    fn finish(&mut self, result: Result<TextRead, String>) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(result);
        }
    }
}

struct WorkerState {
    conn: RustConnection,
    owner_win: Window,
    atoms: X11Atoms,
    owned: OwnedSelectionTable,
    active_read: Option<ActiveRead>,
    pending_loads: VecDeque<PendingLoad>,
}

impl WorkerState {
    fn connect(display_name: Option<&str>) -> Result<Self, String> {
        let (conn, screen_num) = RustConnection::connect(display_name)
            .map_err(|err| format!("failed to connect to X11 display: {err}"))?;
        let screen = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| format!("X11 screen {screen_num} is unavailable"))?;
        let root = screen.root;
        let atoms = X11Atoms::intern(&conn)?;

        let owner_win = conn
            .generate_id()
            .map_err(|err| format!("failed to allocate X11 selection window id: {err}"))?;
        conn.create_window(
            0,
            owner_win,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(|err| format!("failed to create X11 selection window: {err}"))?
        .check()
        .map_err(|err| format!("X11 rejected selection window creation: {err}"))?;
        conn.flush()
            .map_err(|err| format!("failed to flush X11 selection window setup: {err}"))?;

        Ok(Self {
            conn,
            owner_win,
            atoms,
            owned: OwnedSelectionTable::default(),
            active_read: None,
            pending_loads: VecDeque::new(),
        })
    }

    /// Obtain a fresh real X11 server timestamp per ICCCM §2.1 by appending a
    /// zero-length property on `owner_win` and awaiting its `PropertyNotify`.
    ///
    /// Unrelated X11 events arriving while waiting (`SelectionRequest`,
    /// `SelectionClear`, `SelectionNotify`, etc.) are dispatched immediately
    /// instead of dropped.
    fn fetch_server_timestamp(&mut self) -> Result<u32, String> {
        self.conn
            .change_property32(
                PropMode::APPEND,
                self.owner_win,
                self.atoms.timestamp_prop,
                AtomEnum::ATOM,
                &[],
            )
            .map_err(|err| format!("X11 timestamp ChangeProperty: {err}"))?;
        self.conn
            .flush()
            .map_err(|err| format!("X11 timestamp flush: {err}"))?;

        let deadline = Instant::now() + TRANSFER_IDLE_TIMEOUT;
        loop {
            while let Some(event) = self
                .conn
                .poll_for_event()
                .map_err(|err| format!("X11 timestamp poll_for_event: {err}"))?
            {
                if let Event::PropertyNotify(PropertyNotifyEvent {
                    window, atom, time, ..
                }) = &event
                    && *window == self.owner_win
                    && *atom == self.atoms.timestamp_prop
                {
                    return Ok(*time);
                }
                self.handle_x11_event(event);
            }

            let now = Instant::now();
            if now >= deadline {
                return Err("timed out waiting for X11 server timestamp".to_owned());
            }
            let wait = deadline.saturating_duration_since(now);
            let ts = Timespec {
                tv_sec: wait.as_secs() as i64,
                tv_nsec: wait.subsec_nanos() as i64,
            };
            let mut fds = [PollFd::new(self.conn.stream(), PollFlags::IN)];
            match poll(&mut fds, Some(&ts)) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(err) => return Err(format!("X11 timestamp poll failed: {err}")),
            }
        }
    }

    fn handle_store(
        &mut self,
        selection: ClipboardSelection,
        text: Option<String>,
    ) -> Result<(), String> {
        let sel_atom = self.atoms.selection_atom(selection);
        let timestamp = self.fetch_server_timestamp()?;

        match text {
            Some(text) => {
                self.conn
                    .set_selection_owner(self.owner_win, sel_atom, timestamp)
                    .map_err(|err| format!("X11 SetSelectionOwner: {err}"))?;
                let reply = self
                    .conn
                    .get_selection_owner(sel_atom)
                    .map_err(|err| format!("X11 GetSelectionOwner: {err}"))?
                    .reply()
                    .map_err(|err| format!("X11 GetSelectionOwner reply: {err}"))?;
                if reply.owner == self.owner_win {
                    self.owned.record_own(selection, Arc::from(text), timestamp);
                } else {
                    // Another client acquired the selection with a newer server
                    // timestamp before our SetSelectionOwner arrived (ICCCM §2.1).
                    self.owned.clear_local(selection);
                }
            }
            None => {
                // Mirror GNU `Fx_disown_selection_internal` (`src/xselect.c:2686-2707`):
                // only clear the X selection if this process currently owns it,
                // and drop local ownership immediately even if the server omits
                // a synthetic `SelectionClear`.
                let owns = self.owned.get(selection).is_some()
                    || self
                        .conn
                        .get_selection_owner(sel_atom)
                        .ok()
                        .and_then(|c| c.reply().ok())
                        .is_some_and(|r| r.owner == self.owner_win);
                if owns {
                    self.conn
                        .set_selection_owner(NONE, sel_atom, timestamp)
                        .map_err(|err| format!("X11 disown SetSelectionOwner: {err}"))?;
                    self.conn
                        .flush()
                        .map_err(|err| format!("X11 disown flush: {err}"))?;
                }
                self.owned.clear_local(selection);
            }
        }
        Ok(())
    }

    fn handle_owner(&mut self, selection: ClipboardSelection) -> Result<SelectionOwner, String> {
        let sel_atom = self.atoms.selection_atom(selection);
        let reply = self
            .conn
            .get_selection_owner(sel_atom)
            .map_err(|err| format!("X11 GetSelectionOwner: {err}"))?
            .reply()
            .map_err(|err| format!("X11 GetSelectionOwner reply: {err}"))?;
        if reply.owner == NONE {
            self.owned.clear_local(selection);
            Ok(SelectionOwner::None)
        } else if reply.owner == self.owner_win {
            if self.owned.get(selection).is_some() {
                Ok(SelectionOwner::ThisProcess)
            } else {
                Ok(SelectionOwner::None)
            }
        } else {
            self.owned.clear_local(selection);
            Ok(SelectionOwner::OtherProcess)
        }
    }

    fn handle_load(
        &mut self,
        selection: ClipboardSelection,
        reply: Sender<Result<TextRead, String>>,
    ) {
        if self.active_read.is_some() {
            self.pending_loads
                .push_back(PendingLoad { selection, reply });
            return;
        }
        self.start_load(selection, reply);
    }

    fn start_load(
        &mut self,
        selection: ClipboardSelection,
        reply: Sender<Result<TextRead, String>>,
    ) {
        let sel_atom = self.atoms.selection_atom(selection);
        let owner_reply = match self
            .conn
            .get_selection_owner(sel_atom)
            .map_err(|err| format!("X11 GetSelectionOwner: {err}"))
            .and_then(|c| {
                c.reply()
                    .map_err(|err| format!("X11 GetSelectionOwner reply: {err}"))
            }) {
            Ok(reply) => reply,
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };

        if owner_reply.owner == NONE {
            self.owned.clear_local(selection);
            let _ = reply.send(Ok(TextRead::NoSelection));
            return;
        }
        if owner_reply.owner == self.owner_win {
            if let Some(entry) = self.owned.get(selection) {
                let _ = reply.send(Ok(TextRead::Text(SelectionValue::Decoded(
                    entry.text.to_string(),
                ))));
            } else {
                let _ = reply.send(Ok(TextRead::NoSelection));
            }
            return;
        }

        // Foreign owner: clear stale local ownership (in case `SelectionClear`
        // is still behind us in the event queue) and initiate `ConvertSelection`.
        self.owned.clear_local(selection);
        let _ = self
            .conn
            .delete_property(self.owner_win, self.atoms.selection_data);

        let targets = self.atoms.foreign_read_targets();
        let now = Instant::now();
        if let Err(err) = self
            .conn
            .convert_selection(
                self.owner_win,
                sel_atom,
                targets[0],
                self.atoms.selection_data,
                CURRENT_TIME,
            )
            .and_then(|_| self.conn.flush())
        {
            let _ = reply.send(Err(format!("X11 ConvertSelection: {err}")));
            return;
        }

        self.active_read = Some(ActiveRead {
            selection_atom: sel_atom,
            targets,
            target_idx: 0,
            idle_deadline: now + TRANSFER_IDLE_TIMEOUT,
            hard_deadline: now + MAX_TRANSFER_DURATION,
            reply: Some(reply),
        });
    }

    fn pump_next_pending_load(&mut self) {
        while self.active_read.is_none() {
            let Some(next) = self.pending_loads.pop_front() else {
                break;
            };
            self.start_load(next.selection, next.reply);
        }
    }

    fn handle_x11_event(&mut self, event: Event) {
        match event {
            Event::SelectionClear(ev) => self.on_selection_clear(ev),
            Event::SelectionRequest(ev) => self.on_selection_request(ev),
            Event::SelectionNotify(ev) => self.on_selection_notify(ev),
            _ => {}
        }
    }

    fn on_selection_clear(&mut self, ev: SelectionClearEvent) {
        if ev.owner != self.owner_win {
            return;
        }
        if let Some(selection) = self.atoms.selection_from_atom(ev.selection) {
            self.owned.on_selection_clear(selection, ev.time);
        }
    }

    fn on_selection_request(&mut self, ev: SelectionRequestEvent) {
        if ev.owner != self.owner_win {
            return;
        }
        let Some(selection) = self.atoms.selection_from_atom(ev.selection) else {
            self.send_selection_notify(&ev, NONE);
            return;
        };
        let Some(entry) = self.owned.lookup_for_request(selection, ev.time).cloned() else {
            self.send_selection_notify(&ev, NONE);
            return;
        };

        // ICCCM §2.2: obsolete clients may pass `property == None`; use `target`.
        let dest_prop = if ev.property == NONE {
            ev.target
        } else {
            ev.property
        };

        let converted: Option<(Atom, Vec<u8>)> = if ev.target == self.atoms.utf8_string
            || ev.target == self.atoms.text_plain_utf8
            || ev.target == self.atoms.text_plain
        {
            Some((ev.target, entry.text.as_bytes().to_vec()))
        } else if ev.target == self.atoms.text {
            Some((self.atoms.utf8_string, entry.text.as_bytes().to_vec()))
        } else if ev.target == self.atoms.string {
            Some((self.atoms.string, encode_latin1_bytes(&entry.text)))
        } else {
            None
        };

        let Some((reply_type, bytes)) = converted else {
            self.send_selection_notify(&ev, NONE);
            return;
        };

        let write_ok = self
            .conn
            .change_property8(
                PropMode::REPLACE,
                ev.requestor,
                dest_prop,
                reply_type,
                &bytes,
            )
            .ok()
            .and_then(|cookie| cookie.check().ok())
            .is_some();
        let notify_prop = if write_ok { dest_prop } else { NONE };
        self.send_selection_notify(&ev, notify_prop);
    }

    fn send_selection_notify(&self, req: &SelectionRequestEvent, property: Atom) {
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property,
        };
        let _ = self
            .conn
            .send_event(false, req.requestor, EventMask::NO_EVENT, notify);
        let _ = self.conn.flush();
    }

    fn on_selection_notify(&mut self, ev: SelectionNotifyEvent) {
        if ev.requestor != self.owner_win {
            return;
        }
        let Some(mut active) = self.active_read.take() else {
            return;
        };
        if ev.selection != active.selection_atom || ev.target != active.current_target() {
            // Stale notification from an earlier timed-out or unrelated request.
            self.active_read = Some(active);
            return;
        }

        if ev.property == NONE {
            // Owner declined this target; try the next fallback target if any.
            active.target_idx += 1;
            if active.target_idx < active.targets.len() {
                let now = Instant::now();
                if now >= active.hard_deadline {
                    active.finish(Err("X11 clipboard transfer timed out".to_owned()));
                    self.pump_next_pending_load();
                    return;
                }
                let next_target = active.current_target();
                match self
                    .conn
                    .convert_selection(
                        self.owner_win,
                        active.selection_atom,
                        next_target,
                        self.atoms.selection_data,
                        CURRENT_TIME,
                    )
                    .and_then(|_| self.conn.flush())
                {
                    Ok(()) => {
                        active.idle_deadline = now + TRANSFER_IDLE_TIMEOUT;
                        self.active_read = Some(active);
                    }
                    Err(err) => {
                        active.finish(Err(format!("X11 ConvertSelection fallback: {err}")));
                        self.pump_next_pending_load();
                    }
                }
            } else {
                active.finish(Ok(TextRead::TargetUnavailable));
                self.pump_next_pending_load();
            }
            return;
        }

        let read_result = self.read_full_property(ev.property);
        match read_result {
            Ok((actual_type, bytes)) => {
                let value = tag_foreign_bytes(
                    actual_type,
                    self.atoms.utf8_string,
                    self.atoms.text_plain_utf8,
                    bytes,
                );
                active.finish(Ok(TextRead::Text(value)));
            }
            Err(err) => active.finish(Err(err)),
        }
        self.pump_next_pending_load();
    }

    fn read_full_property(&self, property: Atom) -> Result<(Atom, Vec<u8>), String> {
        let mut offset_words: u32 = 0;
        let mut bytes = Vec::new();
        let mut actual_type: Atom = NONE;

        loop {
            let reply = self
                .conn
                .get_property(
                    false,
                    self.owner_win,
                    property,
                    AtomEnum::ANY,
                    offset_words,
                    GET_PROPERTY_LONG_LENGTH,
                )
                .map_err(|err| format!("X11 GetProperty: {err}"))?
                .reply()
                .map_err(|err| format!("X11 GetProperty reply: {err}"))?;

            if offset_words == 0 {
                actual_type = reply.type_;
            }
            if bytes.len().saturating_add(reply.value.len()) > MAX_SELECTION_BYTES {
                let _ = self.conn.delete_property(self.owner_win, property);
                let _ = self.conn.flush();
                return Err("X11 clipboard transfer exceeded size limit".to_owned());
            }
            let chunk_len = reply.value.len();
            bytes.extend_from_slice(&reply.value);
            if reply.bytes_after == 0 || chunk_len == 0 {
                break;
            }
            let words_read = u32::try_from(chunk_len / 4)
                .map_err(|_| "X11 GetProperty offset overflow".to_owned())?;
            if words_read == 0 {
                break;
            }
            offset_words = offset_words
                .checked_add(words_read)
                .ok_or_else(|| "X11 GetProperty offset overflow".to_owned())?;
        }

        let _ = self.conn.delete_property(self.owner_win, property);
        let _ = self.conn.flush();
        Ok((actual_type, bytes))
    }

    fn expire_timed_out_reads(&mut self, now: Instant) {
        let timed_out = self
            .active_read
            .as_ref()
            .is_some_and(|active| now >= active.effective_deadline());
        if timed_out {
            if let Some(mut active) = self.active_read.take() {
                active.finish(Err("X11 clipboard transfer timed out".to_owned()));
            }
            self.pump_next_pending_load();
        }
    }

    fn earliest_deadline(&self) -> Option<Instant> {
        self.active_read
            .as_ref()
            .map(ActiveRead::effective_deadline)
    }

    fn fail_all_pending(&mut self, reason: &str) {
        if let Some(mut active) = self.active_read.take() {
            active.finish(Err(reason.to_owned()));
        }
        while let Some(pending) = self.pending_loads.pop_front() {
            let _ = pending.reply.send(Err(reason.to_owned()));
        }
    }
}

impl Drop for WorkerState {
    fn drop(&mut self) {
        let _ = self.conn.destroy_window(self.owner_win);
        let _ = self.conn.flush();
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

fn run_worker(mut state: WorkerState, commands: Receiver<WorkerCommand>, mut wake_rx: PipeReader) {
    let mut exit_requested = false;

    loop {
        // 1. Drain commands from the caller.
        loop {
            match commands.try_recv() {
                Ok(WorkerCommand::Store {
                    selection,
                    text,
                    reply,
                }) => {
                    let result = state.handle_store(selection, text);
                    let _ = reply.send(result);
                }
                Ok(WorkerCommand::Load { selection, reply }) => {
                    state.handle_load(selection, reply);
                }
                Ok(WorkerCommand::Owner { selection, reply }) => {
                    let result = state.handle_owner(selection);
                    let _ = reply.send(result);
                }
                Ok(WorkerCommand::Exit) | Err(TryRecvError::Disconnected) => {
                    exit_requested = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        if exit_requested {
            state.fail_all_pending("X11 clipboard worker shutting down");
            break;
        }

        // 2. Drain all already-buffered and readable X11 events before polling.
        let mut x11_disconnected = false;
        loop {
            match state.conn.poll_for_event() {
                Ok(Some(event)) => state.handle_x11_event(event),
                Ok(None) => break,
                Err(err) => {
                    tracing::debug!("X11 clipboard event loop ended: {err}");
                    x11_disconnected = true;
                    break;
                }
            }
        }
        if x11_disconnected {
            state.fail_all_pending("X11 clipboard connection closed");
            break;
        }

        // 3. Enforce timeouts on any in-flight foreign read.
        state.expire_timed_out_reads(Instant::now());

        if let Err(err) = state.conn.flush() {
            tracing::debug!("X11 clipboard flush failed: {err}");
            state.fail_all_pending("X11 clipboard connection closed");
            break;
        }

        // 4. Wait until either the X11 socket or wake pipe is ready, or the next
        //    deadline expires.
        let timeout = state.earliest_deadline().map(|deadline| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            Timespec {
                tv_sec: remaining.as_secs() as i64,
                tv_nsec: remaining.subsec_nanos() as i64,
            }
        });
        let mut fds = [
            PollFd::new(state.conn.stream(), PollFlags::IN),
            PollFd::new(&wake_rx, PollFlags::IN),
        ];
        match poll(&mut fds, timeout.as_ref()) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => {
                tracing::debug!("X11 clipboard poll failed: {err}");
                state.fail_all_pending("X11 clipboard poll failed");
                break;
            }
        }
        if fds[1].revents().contains(PollFlags::IN) {
            drain_wake_pipe(&mut wake_rx);
        }
    }
}

/// Client handle to the native X11 selection worker thread.
pub(super) struct X11ClipboardClient {
    commands: Sender<WorkerCommand>,
    wake_tx: PipeWriter,
    worker: Option<JoinHandle<()>>,
}

impl X11ClipboardClient {
    /// Connect to `display_name` (or `$DISPLAY` when `None`) and start the
    /// X11 selection worker thread.
    pub(super) fn connect(display_name: Option<&str>) -> Result<Self, String> {
        let state = WorkerState::connect(display_name)?;
        let (wake_rx, wake_tx) =
            std::io::pipe().map_err(|err| format!("X11 clipboard wake pipe: {err}"))?;
        set_non_blocking(wake_rx.as_fd())?;
        set_non_blocking(wake_tx.as_fd())?;

        let (commands, rx) = crossbeam_channel::unbounded();
        let worker = std::thread::Builder::new()
            .name("neomacs-x11-clipboard".to_owned())
            .spawn(move || run_worker(state, rx, wake_rx))
            .map_err(|err| format!("failed to spawn X11 clipboard worker: {err}"))?;

        Ok(Self {
            commands,
            wake_tx,
            worker: Some(worker),
        })
    }

    fn send_and_wake(&self, cmd: WorkerCommand) -> Result<(), String> {
        self.commands
            .send(cmd)
            .map_err(|_| "X11 clipboard worker is unavailable".to_owned())?;
        let mut wake = &self.wake_tx;
        let _ = wake.write(&WAKE_BYTE);
        Ok(())
    }

    pub(super) fn store(
        &self,
        selection: ClipboardSelection,
        text: Option<String>,
    ) -> Result<(), String> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.send_and_wake(WorkerCommand::Store {
            selection,
            text,
            reply: tx,
        })?;
        rx.recv()
            .map_err(|_| "X11 clipboard worker dropped store reply".to_owned())?
    }

    pub(super) fn load(&self, selection: ClipboardSelection) -> Result<TextRead, String> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.send_and_wake(WorkerCommand::Load {
            selection,
            reply: tx,
        })?;
        rx.recv()
            .map_err(|_| "X11 clipboard worker dropped load reply".to_owned())?
    }

    pub(super) fn owner(&self, selection: ClipboardSelection) -> Result<SelectionOwner, String> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.send_and_wake(WorkerCommand::Owner {
            selection,
            reply: tx,
        })?;
        rx.recv()
            .map_err(|_| "X11 clipboard worker dropped owner reply".to_owned())?
    }
}

impl Drop for X11ClipboardClient {
    fn drop(&mut self) {
        let _ = self.send_and_wake(WorkerCommand::Exit);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
#[path = "tests/x11_clipboard_test.rs"]
mod tests;
