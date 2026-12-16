//! Native X11 selection backend over `x11rb`.
//!
//! The worker owns one X11 connection and an invisible owner window. It
//! services `SelectionRequest` and `SelectionClear` events from its own poll
//! loop, answers foreign `ConvertSelection` reads (accepting both direct and
//! INCR properties), and serves stored offers as direct properties or INCR
//! transfers. Target values stay typed; only the X11 wire encoding happens
//! here, mirroring GNU `src/xselect.c`.

use super::{SelectionRefreshClient, ServiceCommand, reject_command};
use crate::thread_comm::ClipboardCommand;
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use neomacs_display_protocol::{
    AtomName, ForeignSelectionEncoding, MAX_SELECTION_BYTES, SelectionAbsence, SelectionBytes,
    SelectionData, SelectionError, SelectionExistence, SelectionName, SelectionOfferData,
    SelectionOfferEntry, SelectionOperation, SelectionOwner, SelectionReply, SelectionRequest,
    SelectionTarget, SelectionValue, TargetList,
};
use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, poll};
use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask,
    PropMode, Property, SELECTION_NOTIFY_EVENT, SelectionClearEvent, SelectionNotifyEvent,
    SelectionRequestEvent, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const X11_SELECTION_TIMEOUT: Duration = Duration::from_millis(4_500);
const X11_WORKER_POLL_INTERVAL: Duration = Duration::from_millis(100);
const INCR_TRANSFER_TIMEOUT: Duration = Duration::from_secs(10);
/// GetProperty length is expressed in 32-bit units. 64K units is 256 KiB.
const PROPERTY_CHUNK_32_UNITS: u32 = 65_536;
const SELECTION_DATA_PROPERTY: &str = "_NEOMACS_SELECTION_DATA";

fn transport(operation: SelectionOperation, detail: impl std::fmt::Display) -> SelectionError {
    SelectionError::Transport {
        operation,
        detail: detail.to_string(),
    }
}

fn timed_out() -> SelectionError {
    SelectionError::TimedOut {
        timeout_ms: X11_SELECTION_TIMEOUT.as_millis() as u64,
    }
}

/// Wrap-aware X11 timestamp ordering: `later` is after `earlier` when the
/// modular distance is in the first half of the 32-bit timestamp space.
fn time_after(later: u32, earlier: u32) -> bool {
    (later.wrapping_sub(earlier) as i32) > 0
}

/// A SelectionClear with an older last-change time belongs to a superseded
/// claim (GNU xselect.c:1340-1344 ignores it).
fn selection_clear_is_stale(owned_timestamp: u32, event_time: u32) -> bool {
    event_time != 0 && time_after(owned_timestamp, event_time)
}

struct CoreAtoms {
    targets: Atom,
    timestamp: Atom,
    incr: Atom,
    atom: Atom,
    atom_pair: Atom,
    integer: Atom,
    null: Atom,
    property: Atom,
    time_probe: Atom,
}

struct AtomTable {
    by_name: HashMap<String, Atom>,
    by_atom: HashMap<Atom, String>,
    core: CoreAtoms,
}

impl AtomTable {
    fn new(conn: &RustConnection) -> Result<Self, SelectionError> {
        let mut table = Self {
            by_name: HashMap::new(),
            by_atom: HashMap::new(),
            core: CoreAtoms {
                targets: 0,
                timestamp: 0,
                incr: 0,
                atom: 0,
                atom_pair: 0,
                integer: 0,
                null: 0,
                property: 0,
                time_probe: 0,
            },
        };
        let targets = table.intern(conn, "TARGETS")?;
        let timestamp = table.intern(conn, "TIMESTAMP")?;
        let incr = table.intern(conn, "INCR")?;
        let atom = table.intern(conn, "ATOM")?;
        let atom_pair = table.intern(conn, "ATOM_PAIR")?;
        let integer = table.intern(conn, "INTEGER")?;
        let null = table.intern(conn, "NULL")?;
        let property = table.intern(conn, SELECTION_DATA_PROPERTY)?;
        let time_probe = table.intern(conn, "_NEOMACS_SERVER_TIME")?;
        table.core = CoreAtoms {
            targets,
            timestamp,
            incr,
            atom,
            atom_pair,
            integer,
            null,
            property,
            time_probe,
        };
        Ok(table)
    }

    fn intern(&mut self, conn: &RustConnection, name: &str) -> Result<Atom, SelectionError> {
        if let Some(atom) = self.by_name.get(name) {
            return Ok(*atom);
        }
        let atom = conn
            .intern_atom(false, name.as_bytes())
            .map_err(|err| transport(SelectionOperation::Set, err))?
            .reply()
            .map_err(|err| transport(SelectionOperation::Set, err))?
            .atom;
        self.by_name.insert(name.to_owned(), atom);
        self.by_atom.insert(atom, name.to_owned());
        Ok(atom)
    }

    fn name(&mut self, conn: &RustConnection, atom: Atom) -> Result<String, SelectionError> {
        if let Some(name) = self.by_atom.get(&atom) {
            return Ok(name.clone());
        }
        let name = conn
            .get_atom_name(atom)
            .map_err(|err| transport(SelectionOperation::Get, err))?
            .reply()
            .map_err(|err| transport(SelectionOperation::Get, err))?
            .name;
        let name = String::from_utf8_lossy(&name).into_owned();
        self.by_atom.insert(atom, name.clone());
        self.by_name.entry(name.clone()).or_insert(atom);
        Ok(name)
    }
}

#[derive(Clone)]
struct OwnedSelection {
    offer: Arc<SelectionOfferData>,
    timestamp: u32,
}

struct FetchedProperty {
    type_atom: Atom,
    format: u8,
    bytes: Vec<u8>,
}

struct XPropertyData {
    type_atom: Atom,
    format: u8,
    bytes: Vec<u8>,
    item_count: u32,
}

struct PendingIncrSend {
    requestor: Window,
    property: Atom,
    type_atom: Atom,
    format: u8,
    data: Vec<u8>,
    offset: usize,
    bytes_per_chunk: usize,
    deadline: Instant,
}

struct X11Clipboard {
    conn: RustConnection,
    root: Window,
    window: Window,
    atoms: AtomTable,
    owned: HashMap<SelectionName, OwnedSelection>,
    selection_atoms: HashMap<Atom, SelectionName>,
    refresh: SelectionRefreshClient,
    pending_notifies: VecDeque<SelectionNotifyEvent>,
    property_events: VecDeque<(Window, Atom, Property)>,
    outgoing_transfers: Vec<PendingIncrSend>,
    max_request_bytes: usize,
    time_probe_value: u32,
    incoming_requestor: Option<(Window, Atom)>,
}

impl X11Clipboard {
    fn connect(
        display_name: Option<&str>,
        refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        let (conn, screen_num) = RustConnection::connect(display_name)
            .map_err(|err| format!("failed to connect to the X11 display: {err}"))?;
        let root = conn.setup().roots[screen_num].root;
        let window = conn
            .generate_id()
            .map_err(|err| format!("failed to allocate an X11 window id: {err}"))?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(|err| format!("failed to create the X11 selection window: {err}"))?;
        conn.flush()
            .map_err(|err| format!("failed to flush the X11 selection setup: {err}"))?;
        let atoms = AtomTable::new(&conn).map_err(|err| err.to_string())?;
        let max_request_bytes = usize::from(conn.setup().maximum_request_length).saturating_mul(4);
        Ok(Self {
            conn,
            root,
            window,
            atoms,
            owned: HashMap::new(),
            selection_atoms: HashMap::new(),
            refresh,
            pending_notifies: VecDeque::new(),
            property_events: VecDeque::new(),
            outgoing_transfers: Vec::new(),
            max_request_bytes: max_request_bytes.max(4096),
            time_probe_value: 0,
            incoming_requestor: None,
        })
    }

    fn connection_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.conn.stream().as_fd()
    }

    fn shutdown(&mut self) {
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.flush();
    }

    fn intern(&mut self, name: &str) -> Result<Atom, SelectionError> {
        self.atoms.intern(&self.conn, name)
    }

    fn atom_name(&mut self, atom: Atom) -> Result<String, SelectionError> {
        self.atoms.name(&self.conn, atom)
    }

    fn atom_for_selection(&mut self, selection: &SelectionName) -> Result<Atom, SelectionError> {
        let atom = self.intern(selection.symbol_name())?;
        self.selection_atoms.insert(atom, selection.clone());
        Ok(atom)
    }

    fn poll_events(&mut self) {
        loop {
            match self.conn.poll_for_event() {
                Ok(Some(event)) => self.dispatch_event(event),
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!("X11 clipboard connection event error: {err}");
                    break;
                }
            }
        }
    }

    fn dispatch_event(&mut self, event: Event) {
        match event {
            Event::SelectionClear(event) => self.handle_selection_clear(event),
            Event::SelectionRequest(event) => self.handle_selection_request(event),
            Event::SelectionNotify(event) => {
                // Each foreign read uses a unique requestor window, so a late
                // reply for a timed-out read cannot match a later retry.
                self.pending_notifies.push_back(event);
            }
            Event::PropertyNotify(event) => {
                if event.state == Property::DELETE {
                    self.advance_outgoing_transfer(event.window, event.atom);
                }
                if self.incoming_requestor == Some((event.window, event.atom)) {
                    self.property_events
                        .push_back((event.window, event.atom, event.state));
                }
            }
            Event::Error(error) => {
                tracing::debug!("X11 clipboard protocol error: {error:?}");
            }
            _ => {}
        }
    }

    fn handle_selection_clear(&mut self, event: SelectionClearEvent) {
        let Some(selection) = self.selection_atoms.get(&event.selection).cloned() else {
            return;
        };
        let Some(owned) = self.owned.get(&selection) else {
            return;
        };
        // A clear generated before we reasserted ownership carries an older
        // last-change time; GNU xselect.c:1340-1344 ignores it the same way.
        if selection_clear_is_stale(owned.timestamp, event.time) {
            return;
        }
        let Some(owned) = self.owned.remove(&selection) else {
            return;
        };
        self.selection_atoms.remove(&event.selection);
        self.refresh
            .notify_lost(&selection, owned.offer.generation());
    }

    /// Ask the X server for a current timestamp by observing the time of a
    /// PropertyNotify caused by a harmless property write on our own window.
    fn server_time(&mut self, operation: SelectionOperation) -> Result<u32, SelectionError> {
        self.time_probe_value = self.time_probe_value.wrapping_add(1);
        let value = self.time_probe_value.to_ne_bytes();
        self.conn
            .change_property(
                PropMode::REPLACE,
                self.window,
                self.atoms.core.time_probe,
                AtomEnum::INTEGER,
                32,
                1,
                &value,
            )
            .map_err(|err| transport(operation, err))?;
        self.conn.flush().map_err(|err| transport(operation, err))?;
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            while let Some(event) = self
                .conn
                .poll_for_event()
                .map_err(|err| transport(operation, err))?
            {
                if let Event::PropertyNotify(property) = &event
                    && property.window == self.window
                    && property.atom == self.atoms.core.time_probe
                    && property.state == Property::NEW_VALUE
                {
                    return Ok(property.time);
                }
                self.dispatch_event(event);
            }
            if Instant::now() >= deadline {
                return Err(transport(
                    operation,
                    "timed out waiting for the X11 server timestamp",
                ));
            }
            self.poll_x11_until(deadline, "waiting for the X11 server timestamp")
                .map_err(|err| transport(operation, err))?;
        }
    }

    fn create_requestor_window(
        &self,
        operation: SelectionOperation,
    ) -> Result<Window, SelectionError> {
        let window = self
            .conn
            .generate_id()
            .map_err(|err| transport(operation, err))?;
        self.conn
            .create_window(
                0,
                window,
                self.root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                0,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .map_err(|err| transport(operation, err))?;
        Ok(window)
    }

    fn set(
        &mut self,
        selection: &SelectionName,
        offer: Arc<SelectionOfferData>,
    ) -> Result<(), SelectionError> {
        self.poll_events();
        let selection_atom = self.intern(selection.symbol_name())?;
        let timestamp = self.server_time(SelectionOperation::Set)?;
        self.conn
            .set_selection_owner(self.window, selection_atom, timestamp)
            .map_err(|err| transport(SelectionOperation::Set, err))?;
        self.conn
            .flush()
            .map_err(|err| transport(SelectionOperation::Set, err))?;
        self.conn
            .sync()
            .map_err(|err| transport(SelectionOperation::Set, err))?;
        let owner = self
            .conn
            .get_selection_owner(selection_atom)
            .map_err(|err| transport(SelectionOperation::Set, err))?
            .reply()
            .map_err(|err| transport(SelectionOperation::Set, err))?
            .owner;
        if owner != self.window {
            return Err(transport(
                SelectionOperation::Set,
                "X11 selection ownership was not acquired",
            ));
        }
        // A SelectionClear dispatched during the probe may have removed the
        // old mapping; restore it only after the new claim is verified.
        self.selection_atoms
            .insert(selection_atom, selection.clone());
        self.owned
            .insert(selection.clone(), OwnedSelection { offer, timestamp });
        Ok(())
    }

    fn clear(&mut self, selection: &SelectionName) -> Result<(), SelectionError> {
        self.poll_events();
        let Some(owned) = self.owned.get(selection).cloned() else {
            return Ok(());
        };
        let selection_atom = self.atom_for_selection(selection)?;
        // XSetSelectionOwner ignores a time older than the current
        // last-change time, so a peer claim that raced this release is not
        // cleared (ICCCM timestamp release).
        self.conn
            .set_selection_owner(x11rb::NONE, selection_atom, owned.timestamp)
            .map_err(|err| transport(SelectionOperation::Clear, err))?;
        self.conn
            .flush()
            .map_err(|err| transport(SelectionOperation::Clear, err))?;
        self.conn
            .sync()
            .map_err(|err| transport(SelectionOperation::Clear, err))?;
        let owner = self
            .conn
            .get_selection_owner(selection_atom)
            .map_err(|err| transport(SelectionOperation::Clear, err))?
            .reply()
            .map_err(|err| transport(SelectionOperation::Clear, err))?
            .owner;
        if owner == self.window {
            return Err(transport(
                SelectionOperation::Clear,
                "X11 selection release was ignored by the server",
            ));
        }
        self.owned.remove(selection);
        self.selection_atoms.remove(&selection_atom);
        Ok(())
    }

    fn selection_owner_window(
        &mut self,
        selection: &SelectionName,
        operation: SelectionOperation,
    ) -> Result<Window, SelectionError> {
        let selection_atom = self.atom_for_selection(selection)?;
        let reply = self
            .conn
            .get_selection_owner(selection_atom)
            .map_err(|err| transport(operation, err))?
            .reply()
            .map_err(|err| transport(operation, err))?;
        Ok(reply.owner)
    }

    fn owner(&mut self, selection: &SelectionName) -> Result<SelectionOwner, SelectionError> {
        self.poll_events();
        if self.owned.contains_key(selection) {
            return Ok(SelectionOwner::ThisProcess);
        }
        let owner = self.selection_owner_window(selection, SelectionOperation::Owner)?;
        Ok(if owner == 0 {
            SelectionOwner::None
        } else if owner == self.window {
            SelectionOwner::ThisProcess
        } else {
            SelectionOwner::OtherProcess
        })
    }

    fn existence(
        &mut self,
        selection: &SelectionName,
    ) -> Result<SelectionExistence, SelectionError> {
        self.poll_events();
        if self.owned.contains_key(selection) {
            return Ok(SelectionExistence::Present);
        }
        let owner = self.selection_owner_window(selection, SelectionOperation::Exists)?;
        Ok(if owner == 0 {
            SelectionExistence::Absent
        } else {
            SelectionExistence::Present
        })
    }

    fn get(
        &mut self,
        selection: &SelectionName,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        self.poll_events();
        if let Some(owned) = self.owned.get(selection).cloned() {
            let offer =
                if owned.offer.request_time() && !matches!(request, SelectionRequest::Timestamp) {
                    match self.refresh.refresh(selection, owned.offer.generation()) {
                        Some(refreshed) => refreshed,
                        None => {
                            return Ok(SelectionReply::Absent(SelectionAbsence::NoSelection));
                        }
                    }
                } else {
                    owned.offer
                };
            return Ok(reply_from_offer(&offer, request));
        }

        let selection_atom = self.atom_for_selection(selection)?;
        let owner_reply = self
            .conn
            .get_selection_owner(selection_atom)
            .map_err(|err| transport(SelectionOperation::Get, err))?
            .reply()
            .map_err(|err| transport(SelectionOperation::Get, err))?;
        if owner_reply.owner == 0 {
            return Ok(SelectionReply::Absent(SelectionAbsence::NoSelection));
        }
        if owner_reply.owner == self.window {
            return Ok(SelectionReply::Absent(SelectionAbsence::NoSelection));
        }

        let (target_atom, is_targets) = match request {
            SelectionRequest::Targets => (self.atoms.core.targets, true),
            SelectionRequest::Timestamp => (self.atoms.core.timestamp, false),
            SelectionRequest::Target(target) => (self.intern(target.as_str())?, false),
        };
        let requestor = self.create_requestor_window(SelectionOperation::Get)?;
        let property = self.atoms.core.property;
        self.incoming_requestor = Some((requestor, property));
        let result = self.get_foreign(requestor, selection_atom, target_atom, request, is_targets);
        self.incoming_requestor = None;
        let _ = self.conn.delete_property(requestor, property);
        let _ = self.conn.destroy_window(requestor);
        let _ = self.conn.flush();
        self.pending_notifies
            .retain(|notify| notify.requestor != requestor);
        self.property_events
            .retain(|(window, _, _)| *window != requestor);
        result
    }

    fn get_foreign(
        &mut self,
        requestor: Window,
        selection_atom: Atom,
        target_atom: Atom,
        request: &SelectionRequest,
        is_targets: bool,
    ) -> Result<SelectionReply, SelectionError> {
        let property = self.atoms.core.property;
        let _ = self.conn.delete_property(requestor, property);
        self.conn
            .convert_selection(
                requestor,
                selection_atom,
                target_atom,
                property,
                x11rb::CURRENT_TIME,
            )
            .map_err(|err| transport(SelectionOperation::Get, err))?;
        self.conn
            .flush()
            .map_err(|err| transport(SelectionOperation::Get, err))?;
        let deadline = Instant::now() + X11_SELECTION_TIMEOUT;
        let notify =
            self.wait_for_selection_notify(requestor, selection_atom, target_atom, deadline)?;
        let Some(notify) = notify else {
            return Err(timed_out());
        };
        if notify.property == 0 {
            let owner = self
                .conn
                .get_selection_owner(selection_atom)
                .map_err(|err| transport(SelectionOperation::Get, err))?
                .reply()
                .map_err(|err| transport(SelectionOperation::Get, err))?
                .owner;
            return Ok(SelectionReply::Absent(if owner == 0 {
                SelectionAbsence::NoSelection
            } else {
                SelectionAbsence::TargetUnavailable
            }));
        }

        let fetched = self.receive_property(requestor, notify.property, deadline)?;
        let Some(fetched) = fetched else {
            return Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable));
        };
        self.decode_property(fetched, request, is_targets)
    }

    fn wait_for_selection_notify(
        &mut self,
        requestor: Window,
        selection: Atom,
        target: Atom,
        deadline: Instant,
    ) -> Result<Option<SelectionNotifyEvent>, SelectionError> {
        loop {
            self.poll_events();
            while let Some(notify) = self.pending_notifies.pop_front() {
                if notify.requestor == requestor
                    && notify.selection == selection
                    && notify.target == target
                {
                    return Ok(Some(notify));
                }
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            self.poll_x11_until(deadline, "waiting for SelectionNotify")?;
        }
    }

    fn poll_x11_until(&mut self, deadline: Instant, detail: &str) -> Result<(), SelectionError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = remaining.min(X11_WORKER_POLL_INTERVAL);
        let timespec = Timespec::try_from(timeout).unwrap_or(Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        });
        let fd = self.connection_fd();
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        match poll(&mut fds, Some(&timespec)) {
            Ok(_) => Ok(()),
            Err(rustix::io::Errno::INTR) => Ok(()),
            Err(err) => Err(transport(
                SelectionOperation::Get,
                format!("X11 poll while {detail}: {err}"),
            )),
        }
    }

    fn receive_property(
        &mut self,
        window: Window,
        property: Atom,
        deadline: Instant,
    ) -> Result<Option<FetchedProperty>, SelectionError> {
        let Some(first) = self.read_property_once(window, property)? else {
            return Ok(None);
        };
        if first.type_atom != self.atoms.core.incr {
            let _ = self.conn.delete_property(window, property);
            let _ = self.conn.flush();
            return Ok(Some(first));
        }
        // Acknowledge the INCR sentinel; the owner now writes the first chunk.
        self.conn
            .delete_property(window, property)
            .map_err(|err| transport(SelectionOperation::Get, err))?;
        self.conn
            .flush()
            .map_err(|err| transport(SelectionOperation::Get, err))?;
        self.remove_property_events(window, property);
        let mut bytes = Vec::new();
        let mut type_atom = None;
        let mut format = None;
        loop {
            if Instant::now() >= deadline {
                return Err(timed_out());
            }
            self.wait_for_property_new_value(window, property, deadline)?;
            let Some(chunk) = self.read_property_once(window, property)? else {
                return Err(transport(
                    SelectionOperation::Get,
                    "X11 INCR chunk property disappeared",
                ));
            };
            let _ = self.conn.delete_property(window, property);
            let _ = self.conn.flush();
            self.remove_property_events(window, property);
            type_atom.get_or_insert(chunk.type_atom);
            format.get_or_insert(chunk.format);
            if chunk.bytes.is_empty() {
                break;
            }
            if bytes.len().saturating_add(chunk.bytes.len()) > MAX_SELECTION_BYTES {
                return Err(SelectionError::TooLarge {
                    limit: MAX_SELECTION_BYTES,
                });
            }
            bytes.extend_from_slice(&chunk.bytes);
        }
        Ok(Some(FetchedProperty {
            type_atom: type_atom.unwrap_or(0),
            format: format.unwrap_or(0),
            bytes,
        }))
    }

    fn remove_property_events(&mut self, window: Window, atom: Atom) {
        self.property_events
            .retain(|(event_window, event_atom, _)| *event_window != window || *event_atom != atom);
    }

    fn wait_for_property_new_value(
        &mut self,
        window: Window,
        property: Atom,
        deadline: Instant,
    ) -> Result<(), SelectionError> {
        loop {
            self.poll_events();
            if let Some(index) =
                self.property_events
                    .iter()
                    .position(|(event_window, atom, state)| {
                        *event_window == window
                            && *atom == property
                            && *state == Property::NEW_VALUE
                    })
            {
                self.property_events.remove(index);
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(timed_out());
            }
            self.poll_x11_until(deadline, "waiting for an INCR chunk")?;
        }
    }

    fn read_property_once(
        &mut self,
        window: Window,
        property: Atom,
    ) -> Result<Option<FetchedProperty>, SelectionError> {
        let mut offset_units: u32 = 0;
        let mut bytes = Vec::new();
        let mut type_atom = None;
        let mut format = None;
        loop {
            let reply = self
                .conn
                .get_property(
                    false,
                    window,
                    property,
                    AtomEnum::ANY,
                    offset_units,
                    PROPERTY_CHUNK_32_UNITS,
                )
                .map_err(|err| transport(SelectionOperation::Get, err))?
                .reply()
                .map_err(|err| transport(SelectionOperation::Get, err))?;
            if reply.type_ == 0 || reply.format == 0 {
                if bytes.is_empty() && offset_units == 0 {
                    return Ok(None);
                }
                break;
            }
            if offset_units == 0 {
                type_atom.get_or_insert(reply.type_);
                format.get_or_insert(reply.format);
            }
            if bytes.len().saturating_add(reply.value.len()) > MAX_SELECTION_BYTES {
                return Err(SelectionError::TooLarge {
                    limit: MAX_SELECTION_BYTES,
                });
            }
            bytes.extend_from_slice(&reply.value);
            if reply.bytes_after == 0 {
                break;
            }
            let read_units = u32::try_from(reply.value.len() / 4).unwrap_or(0);
            if read_units == 0 {
                return Err(transport(
                    SelectionOperation::Get,
                    "X11 GetProperty made no progress",
                ));
            }
            offset_units = offset_units.checked_add(read_units).ok_or_else(|| {
                transport(SelectionOperation::Get, "X11 property offset overflow")
            })?;
        }
        Ok(Some(FetchedProperty {
            type_atom: type_atom.unwrap_or(0),
            format: format.unwrap_or(0),
            bytes,
        }))
    }

    fn decode_property(
        &mut self,
        property: FetchedProperty,
        request: &SelectionRequest,
        is_targets: bool,
    ) -> Result<SelectionReply, SelectionError> {
        if property.type_atom == self.atoms.core.null {
            return Ok(SelectionReply::Data(SelectionValue::Data(
                SelectionData::Null,
            )));
        }
        let type_is_atom = property.type_atom == self.atoms.core.atom
            || property.type_atom == self.atoms.core.atom_pair;
        let type_is_integer = property.type_atom == self.atoms.core.integer;
        let type_name = self.atom_name(property.type_atom).unwrap_or_default();
        let data = match property.format {
            8 => SelectionData::Bytes(SelectionBytes::from_vec(property.bytes)),
            16 => decode_property_16(&property.bytes, type_is_integer)?,
            32 if type_is_atom => {
                let mut atoms = Vec::with_capacity(property.bytes.len() / 4);
                for chunk in property.bytes.chunks_exact(4) {
                    let atom = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    let name = self.atom_name(atom)?;
                    atoms.push(AtomName::new(name).map_err(SelectionError::InvalidName)?);
                }
                if atoms.len() == 1 {
                    SelectionData::Atom(atoms.remove(0))
                } else {
                    SelectionData::Atoms(atoms)
                }
            }
            32 => decode_property_32(&property.bytes, type_is_integer)?,
            format => {
                return Err(transport(
                    SelectionOperation::Get,
                    format!("X11 selection property has unsupported format {format}"),
                ));
            }
        };
        if is_targets {
            let targets = match &data {
                SelectionData::Atoms(atoms) => TargetList::new(
                    atoms
                        .iter()
                        .filter_map(|atom| SelectionTarget::new(atom.as_str()).ok()),
                ),
                SelectionData::Atom(atom) => TargetList::new(
                    SelectionTarget::new(atom.as_str())
                        .into_iter()
                        .collect::<Vec<_>>(),
                ),
                _ => return Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable)),
            };
            let _ = request;
            return Ok(SelectionReply::Targets(targets));
        }
        Ok(SelectionReply::Data(match data {
            SelectionData::Bytes(bytes) => SelectionValue::Foreign {
                data: SelectionData::Bytes(bytes),
                encoding: ForeignSelectionEncoding::from_wire_type(&type_name),
            },
            other => SelectionValue::Data(other),
        }))
    }

    fn handle_selection_request(&mut self, event: SelectionRequestEvent) {
        let Some(selection) = self.selection_atoms.get(&event.selection).cloned() else {
            self.decline_selection_request(&event);
            return;
        };
        let Some(owned) = self.owned.get(&selection).cloned() else {
            self.decline_selection_request(&event);
            return;
        };
        if event.time != 0 && time_after(owned.timestamp, event.time) {
            self.decline_selection_request(&event);
            return;
        }
        let property = if event.property == 0 {
            event.target
        } else {
            event.property
        };
        let request = if event.target == self.atoms.core.targets {
            SelectionRequest::Targets
        } else if event.target == self.atoms.core.timestamp {
            SelectionRequest::Timestamp
        } else {
            let name = match self.atom_name(event.target) {
                Ok(name) => name,
                Err(_) => {
                    self.decline_selection_request(&event);
                    return;
                }
            };
            match SelectionTarget::new(&name) {
                Ok(target) => SelectionRequest::from_target(target),
                Err(_) => {
                    self.decline_selection_request(&event);
                    return;
                }
            }
        };
        let offer = if owned.offer.request_time() && !matches!(request, SelectionRequest::Timestamp)
        {
            match self.refresh.refresh(&selection, owned.offer.generation()) {
                Some(refreshed) => refreshed,
                None => {
                    self.decline_selection_request(&event);
                    return;
                }
            }
        } else {
            owned.offer
        };
        let Some(data) = self.property_for_request(&offer, &request, owned.timestamp) else {
            self.decline_selection_request(&event);
            return;
        };
        self.send_selection_property(&event, property, data);
    }

    fn property_for_request(
        &mut self,
        offer: &SelectionOfferData,
        request: &SelectionRequest,
        timestamp: u32,
    ) -> Option<XPropertyData> {
        match request {
            SelectionRequest::Targets => {
                let mut atoms = Vec::with_capacity(offer.entries().len() + 3);
                atoms.push(self.atoms.core.targets);
                atoms.push(self.atoms.core.timestamp);
                atoms.push(self.intern("MULTIPLE").ok()?);
                for entry in offer.entries() {
                    atoms.push(self.intern(entry.advertised().as_str()).ok()?);
                }
                Some(XPropertyData {
                    type_atom: self.atoms.core.atom,
                    format: 32,
                    item_count: atoms.len() as u32,
                    bytes: atoms.into_iter().flat_map(u32::to_ne_bytes).collect(),
                })
            }
            SelectionRequest::Timestamp => Some(XPropertyData {
                type_atom: self.atoms.core.integer,
                format: 32,
                item_count: 1,
                bytes: timestamp.to_ne_bytes().to_vec(),
            }),
            SelectionRequest::Target(target) => {
                let entry = offer.entry_for(target)?;
                self.property_for_entry(entry).ok()
            }
        }
    }

    fn property_for_entry(
        &mut self,
        entry: &SelectionOfferEntry,
    ) -> Result<XPropertyData, SelectionError> {
        let data = entry.data();
        let type_atom = if let Some(wire_type) = entry.wire_type() {
            self.intern(wire_type.as_str())?
        } else {
            match data {
                SelectionData::Null => self.atoms.core.null,
                SelectionData::Atom(_) | SelectionData::Atoms(_) => self.atoms.core.atom,
                SelectionData::Int16(_)
                | SelectionData::UInt16(_)
                | SelectionData::Int16List(_)
                | SelectionData::UInt16List(_)
                | SelectionData::Int32(_)
                | SelectionData::UInt32(_)
                | SelectionData::Int32List(_)
                | SelectionData::UInt32List(_) => self.atoms.core.integer,
                SelectionData::Bytes(_) => {
                    let name = entry
                        .effective_wire_type()
                        .map(|name| name.as_str().to_owned())
                        .unwrap_or_else(|_| "STRING".to_owned());
                    self.atoms.intern(&self.conn, &name)?
                }
            }
        };
        let (format, item_count, bytes) = match data {
            SelectionData::Null => (32, 0, Vec::new()),
            SelectionData::Bytes(bytes) => (8, bytes.len() as u32, bytes.as_slice().to_vec()),
            SelectionData::Atom(atom) => {
                let atom = self.intern(atom.as_str())?;
                (32, 1, atom.to_ne_bytes().to_vec())
            }
            SelectionData::Atoms(atoms) => {
                let mut bytes = Vec::with_capacity(atoms.len() * 4);
                for atom in atoms {
                    bytes.extend_from_slice(&self.intern(atom.as_str())?.to_ne_bytes());
                }
                (32, atoms.len() as u32, bytes)
            }
            SelectionData::Int16(value) => (16, 1, value.to_ne_bytes().to_vec()),
            SelectionData::UInt16(value) => (16, 1, value.to_ne_bytes().to_vec()),
            SelectionData::Int16List(values) => {
                let mut bytes = Vec::with_capacity(values.len() * 2);
                for value in values {
                    bytes.extend_from_slice(&value.to_ne_bytes());
                }
                (16, values.len() as u32, bytes)
            }
            SelectionData::UInt16List(values) => {
                let mut bytes = Vec::with_capacity(values.len() * 2);
                for value in values {
                    bytes.extend_from_slice(&value.to_ne_bytes());
                }
                (16, values.len() as u32, bytes)
            }
            SelectionData::Int32(value) => (32, 1, value.to_ne_bytes().to_vec()),
            SelectionData::UInt32(value) => (32, 1, value.to_ne_bytes().to_vec()),
            SelectionData::Int32List(values) => {
                let mut bytes = Vec::with_capacity(values.len() * 4);
                for value in values {
                    bytes.extend_from_slice(&value.to_ne_bytes());
                }
                (32, values.len() as u32, bytes)
            }
            SelectionData::UInt32List(values) => {
                let mut bytes = Vec::with_capacity(values.len() * 4);
                for value in values {
                    bytes.extend_from_slice(&value.to_ne_bytes());
                }
                (32, values.len() as u32, bytes)
            }
        };
        Ok(XPropertyData {
            type_atom,
            format,
            item_count,
            bytes,
        })
    }

    fn send_selection_property(
        &mut self,
        event: &SelectionRequestEvent,
        property: Atom,
        data: XPropertyData,
    ) {
        let direct_limit = self.max_request_bytes.saturating_sub(1024).max(4096);
        if data.bytes.len() > direct_limit && !data.bytes.is_empty() {
            let len_bytes = (data.bytes.len() as u32).to_ne_bytes();
            if self
                .conn
                .change_property(
                    PropMode::REPLACE,
                    event.requestor,
                    property,
                    self.atoms.core.incr,
                    32,
                    1,
                    &len_bytes,
                )
                .is_err()
            {
                self.decline_selection_request(event);
                return;
            }
            let _ = self.conn.change_window_attributes(
                event.requestor,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            );
            let item_size = usize::from(data.format / 8).max(1);
            let bytes_per_chunk = (direct_limit / item_size) * item_size;
            struct PendingInit {
                requestor: Window,
                property: Atom,
                type_atom: Atom,
                format: u8,
                data: Vec<u8>,
                bytes_per_chunk: usize,
            }
            let init = PendingInit {
                requestor: event.requestor,
                property,
                type_atom: data.type_atom,
                format: data.format,
                data: data.bytes,
                bytes_per_chunk,
            };
            self.outgoing_transfers.push(PendingIncrSend {
                requestor: init.requestor,
                property: init.property,
                type_atom: init.type_atom,
                format: init.format,
                data: init.data,
                offset: 0,
                bytes_per_chunk: init.bytes_per_chunk,
                deadline: Instant::now() + INCR_TRANSFER_TIMEOUT,
            });
        } else if self
            .conn
            .change_property(
                PropMode::REPLACE,
                event.requestor,
                property,
                data.type_atom,
                data.format,
                data.item_count,
                &data.bytes,
            )
            .is_err()
        {
            self.decline_selection_request(event);
            return;
        }
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: event.time,
            requestor: event.requestor,
            selection: event.selection,
            target: event.target,
            property,
        };
        let encoded: [u8; 32] = notify.into();
        let _ = self
            .conn
            .send_event(false, event.requestor, EventMask::NO_EVENT, encoded);
        let _ = self.conn.flush();
    }

    fn advance_outgoing_transfer(&mut self, requestor: Window, property: Atom) {
        let Some(index) = self
            .outgoing_transfers
            .iter()
            .position(|transfer| transfer.requestor == requestor && transfer.property == property)
        else {
            return;
        };
        let finished = {
            let transfer = &mut self.outgoing_transfers[index];
            if transfer.offset >= transfer.data.len() {
                let _ = self.conn.change_property(
                    PropMode::REPLACE,
                    transfer.requestor,
                    transfer.property,
                    transfer.type_atom,
                    transfer.format,
                    0,
                    &[],
                );
                true
            } else {
                let item_size = usize::from(transfer.format / 8).max(1);
                let end = transfer
                    .offset
                    .saturating_add(transfer.bytes_per_chunk)
                    .min(transfer.data.len());
                let end = transfer.offset + ((end - transfer.offset) / item_size) * item_size;
                let end = if end == transfer.offset {
                    transfer.data.len()
                } else {
                    end
                };
                let chunk = &transfer.data[transfer.offset..end];
                let items = (chunk.len() / item_size) as u32;
                let _ = self.conn.change_property(
                    PropMode::REPLACE,
                    transfer.requestor,
                    transfer.property,
                    transfer.type_atom,
                    transfer.format,
                    items,
                    chunk,
                );
                transfer.offset = end;
                false
            }
        };
        if finished {
            self.outgoing_transfers.remove(index);
            if !self
                .outgoing_transfers
                .iter()
                .any(|transfer| transfer.requestor == requestor)
            {
                let _ = self.conn.change_window_attributes(
                    requestor,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
                );
            }
        }
        let _ = self.conn.flush();
    }

    fn purge_expired_transfers(&mut self, now: Instant) {
        let mut index = 0;
        while index < self.outgoing_transfers.len() {
            if now >= self.outgoing_transfers[index].deadline {
                let transfer = self.outgoing_transfers.swap_remove(index);
                if !self
                    .outgoing_transfers
                    .iter()
                    .any(|other| other.requestor == transfer.requestor)
                {
                    let _ = self.conn.change_window_attributes(
                        transfer.requestor,
                        &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
                    );
                }
            } else {
                index += 1;
            }
        }
    }

    fn decline_selection_request(&mut self, event: &SelectionRequestEvent) {
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: event.time,
            requestor: event.requestor,
            selection: event.selection,
            target: event.target,
            property: x11rb::NONE,
        };
        let encoded: [u8; 32] = notify.into();
        let _ = self
            .conn
            .send_event(false, event.requestor, EventMask::NO_EVENT, encoded);
        let _ = self.conn.flush();
    }
}

fn reply_from_offer(offer: &SelectionOfferData, request: &SelectionRequest) -> SelectionReply {
    match request {
        SelectionRequest::Targets => SelectionReply::Targets(TargetList::new(
            offer
                .entries()
                .iter()
                .map(|entry| entry.advertised().clone()),
        )),
        SelectionRequest::Timestamp => SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
        SelectionRequest::Target(target) => match offer.entry_for(target) {
            Some(entry) => {
                SelectionReply::Data(super::local_value_from_entry(entry, offer.decoded_text()))
            }
            None => SelectionReply::Absent(SelectionAbsence::TargetUnavailable),
        },
    }
}

fn decode_property_16(bytes: &[u8], signed: bool) -> Result<SelectionData, SelectionError> {
    if bytes.len() % 2 != 0 {
        return Err(transport(
            SelectionOperation::Get,
            "X11 format-16 property has a trailing byte",
        ));
    }
    let values: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_ne_bytes([chunk[0], chunk[1]]))
        .collect();
    Ok(if signed {
        let signed: Vec<i16> = values.into_iter().map(|value| value as i16).collect();
        if signed.len() == 1 {
            SelectionData::Int16(signed[0])
        } else {
            SelectionData::Int16List(signed)
        }
    } else if values.len() == 1 {
        SelectionData::UInt16(values[0])
    } else {
        SelectionData::UInt16List(values)
    })
}

fn decode_property_32(bytes: &[u8], signed: bool) -> Result<SelectionData, SelectionError> {
    if bytes.len() % 4 != 0 {
        return Err(transport(
            SelectionOperation::Get,
            "X11 format-32 property has a trailing byte",
        ));
    }
    let values: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|chunk| u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect();
    Ok(if signed {
        let signed: Vec<i32> = values.into_iter().map(|value| value as i32).collect();
        if signed.len() == 1 {
            SelectionData::Int32(signed[0])
        } else {
            SelectionData::Int32List(signed)
        }
    } else if values.len() == 1 {
        SelectionData::UInt32(values[0])
    } else {
        SelectionData::UInt32List(values)
    })
}

fn execute_x11_command(state: &mut X11Clipboard, command: ClipboardCommand) {
    match command {
        ClipboardCommand::SetSelection {
            selection,
            offer,
            reply,
            ..
        } => {
            let result = state.set(&selection, offer);
            if let Err(err) = &result {
                tracing::warn!(?selection, "X11 selection set failed: {err}");
            }
            let _ = reply.send(result);
        }
        ClipboardCommand::ClearSelection {
            selection, reply, ..
        } => {
            let result = state.clear(&selection);
            if let Err(err) = &result {
                tracing::warn!(?selection, "X11 selection clear failed: {err}");
            }
            let _ = reply.send(result);
        }
        ClipboardCommand::GetSelection {
            selection,
            request,
            reply,
            ..
        } => {
            let result = state.get(&selection, &request);
            if let Err(err) = &result {
                tracing::warn!(?selection, ?request, "X11 selection read failed: {err}");
            }
            let _ = reply.send(result);
        }
        ClipboardCommand::GetExistence {
            selection, reply, ..
        } => {
            let result = state.existence(&selection);
            if let Err(err) = &result {
                tracing::warn!(?selection, "X11 selection existence query failed: {err}");
            }
            let _ = reply.send(result);
        }
        ClipboardCommand::GetOwnership {
            selection, reply, ..
        } => {
            let result = state.owner(&selection);
            if let Err(err) = &result {
                tracing::warn!(?selection, "X11 selection ownership query failed: {err}");
            }
            let _ = reply.send(result);
        }
    }
}

fn drain_eventfd(fd: &OwnedFd) {
    let mut value = [0u8; 8];
    loop {
        match rustix::io::read(fd, &mut value) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => break,
        }
    }
}

fn signal_eventfd(fd: &OwnedFd) {
    let _ = rustix::io::write(fd, &1u64.to_ne_bytes());
}

fn run_x11_worker(mut state: X11Clipboard, commands: Receiver<ServiceCommand>, wake: Arc<OwnedFd>) {
    loop {
        drain_eventfd(&wake);
        loop {
            match commands.try_recv() {
                Ok(ServiceCommand::Request(command)) if command.is_expired() => {
                    reject_command(command, &SelectionError::TimedOut { timeout_ms: 0 });
                }
                Ok(ServiceCommand::Request(command)) => {
                    execute_x11_command(&mut state, command);
                }
                Ok(ServiceCommand::Shutdown { acknowledged }) => {
                    state.shutdown();
                    let _ = acknowledged.send(());
                    return;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    state.shutdown();
                    return;
                }
            }
        }
        state.poll_events();
        state.purge_expired_transfers(Instant::now());
        let timeout = Timespec::try_from(X11_WORKER_POLL_INTERVAL).unwrap_or(Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        });
        let conn_fd = state.connection_fd();
        let mut fds = [
            PollFd::new(&conn_fd, PollFlags::IN),
            PollFd::new(&*wake, PollFlags::IN),
        ];
        match poll(&mut fds, Some(&timeout)) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(err) => {
                tracing::warn!("X11 clipboard worker poll failed: {err}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

pub(crate) struct X11ClipboardWorker {
    commands: Sender<ServiceCommand>,
    wake: Arc<OwnedFd>,
    worker: Option<JoinHandle<()>>,
}

impl X11ClipboardWorker {
    pub(crate) fn start(
        display_name: Option<&str>,
        refresh: SelectionRefreshClient,
    ) -> Result<Self, String> {
        let state = X11Clipboard::connect(display_name, refresh)?;
        let wake = Arc::new(
            rustix::event::eventfd(0, EventfdFlags::NONBLOCK | EventfdFlags::CLOEXEC)
                .map_err(|err| format!("failed to create the X11 clipboard wake fd: {err}"))?,
        );
        let (commands, receiver) = crossbeam_channel::bounded(super::REQUEST_QUEUE_CAPACITY);
        let thread_wake = Arc::clone(&wake);
        let worker = std::thread::Builder::new()
            .name("neomacs-x11-clipboard".to_owned())
            .spawn(move || run_x11_worker(state, receiver, thread_wake))
            .map_err(|err| format!("failed to start the X11 clipboard worker: {err}"))?;
        Ok(Self {
            commands,
            wake,
            worker: Some(worker),
        })
    }

    pub(crate) fn submit(&self, command: ClipboardCommand) {
        let operation = command.operation();
        match self.commands.try_send(ServiceCommand::Request(command)) {
            Ok(()) => signal_eventfd(&self.wake),
            Err(crossbeam_channel::TrySendError::Full(ServiceCommand::Request(command))) => {
                reject_command(
                    command,
                    &transport(operation, "clipboard worker queue is full"),
                );
            }
            Err(crossbeam_channel::TrySendError::Disconnected(ServiceCommand::Request(
                command,
            ))) => {
                reject_command(
                    command,
                    &transport(operation, "clipboard worker is unavailable"),
                );
            }
            Err(_) => unreachable!("submit only sends clipboard requests"),
        }
    }
}

impl Drop for X11ClipboardWorker {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let (acknowledged, acknowledgement) = crossbeam_channel::bounded(1);
        match self
            .commands
            .try_send(ServiceCommand::Shutdown { acknowledged })
        {
            Ok(()) => signal_eventfd(&self.wake),
            Err(crossbeam_channel::TrySendError::Full(_)) => {
                tracing::warn!("X11 clipboard worker queue is full during shutdown; detaching it");
                return;
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                if worker.join().is_err() {
                    tracing::warn!("X11 clipboard worker panicked");
                }
                return;
            }
        }
        if acknowledgement
            .recv_timeout(super::WORKER_SHUTDOWN_TIMEOUT)
            .is_err()
        {
            tracing::warn!("X11 clipboard worker did not stop promptly; detaching it");
            return;
        }
        if worker.join().is_err() {
            tracing::warn!("X11 clipboard worker panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::{ClipboardService, SelectionRefreshClient};
    use crate::thread_comm::InputEvent as DisplayInputEvent;
    use neomacs_display_protocol::{
        KnownTarget, SelectionBytes, SelectionData, SelectionExistence, SelectionOfferEntry,
        SelectionOwner, SelectionRequest as ProtocolRequest, SelectionTarget, SelectionValue,
    };

    struct Xvfb {
        dir: tempfile::TempDir,
        session: neomacs_infra::display::DisplaySession,
        display: String,
        previous_xauthority: Option<std::ffi::OsString>,
    }

    impl Xvfb {
        fn start() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let session = neomacs_infra::display::start_xvfb_with_dpi(dir.path(), 1280, 800, 100)
                .expect("Xvfb must start cleanly");
            let display = session
                .env()
                .iter()
                .find(|(key, _)| key == "DISPLAY")
                .map(|(_, value)| value.clone())
                .expect("DISPLAY");
            let previous_xauthority = std::env::var_os("XAUTHORITY");
            let xauthority = session
                .env()
                .iter()
                .find(|(key, _)| key == "XAUTHORITY")
                .map(|(_, value)| value.clone());
            // SAFETY: nextest runs each unit test in its own process.
            unsafe {
                match xauthority {
                    Some(value) => std::env::set_var("XAUTHORITY", value),
                    None => std::env::remove_var("XAUTHORITY"),
                }
            }
            Self {
                dir,
                session,
                display,
                previous_xauthority,
            }
        }
    }

    impl Drop for Xvfb {
        fn drop(&mut self) {
            // SAFETY: restore the process environment before the test exits.
            unsafe {
                match &self.previous_xauthority {
                    Some(value) => std::env::set_var("XAUTHORITY", value),
                    None => std::env::remove_var("XAUTHORITY"),
                }
            }
            let _ = &self.dir;
            let _ = &self.session;
        }
    }

    fn pipe_timeout() -> Duration {
        Duration::from_secs(5)
    }

    fn set_selection(
        service: &ClipboardService,
        selection: &SelectionName,
        offer: Option<Arc<SelectionOfferData>>,
    ) -> Result<(), SelectionError> {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        let expires_at = Instant::now() + pipe_timeout();
        let command = match offer {
            Some(offer) => ClipboardCommand::SetSelection {
                selection: selection.clone(),
                offer,
                expires_at,
                reply: sender,
            },
            None => ClipboardCommand::ClearSelection {
                selection: selection.clone(),
                expires_at,
                reply: sender,
            },
        };
        service.submit(command);
        receiver
            .recv_timeout(pipe_timeout())
            .expect("set/clear reply")
    }

    fn get_selection(
        service: &ClipboardService,
        selection: &SelectionName,
        request: ProtocolRequest,
    ) -> Result<SelectionReply, SelectionError> {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        service.submit(ClipboardCommand::GetSelection {
            selection: selection.clone(),
            request,
            expires_at: Instant::now() + pipe_timeout(),
            reply: sender,
        });
        receiver.recv_timeout(pipe_timeout()).expect("get reply")
    }

    fn get_owner(
        service: &ClipboardService,
        selection: &SelectionName,
    ) -> Result<SelectionOwner, SelectionError> {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        service.submit(ClipboardCommand::GetOwnership {
            selection: selection.clone(),
            expires_at: Instant::now() + pipe_timeout(),
            reply: sender,
        });
        receiver.recv_timeout(pipe_timeout()).expect("owner reply")
    }

    fn get_existence(
        service: &ClipboardService,
        selection: &SelectionName,
    ) -> Result<SelectionExistence, SelectionError> {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        service.submit(ClipboardCommand::GetExistence {
            selection: selection.clone(),
            expires_at: Instant::now() + pipe_timeout(),
            reply: sender,
        });
        receiver
            .recv_timeout(pipe_timeout())
            .expect("existence reply")
    }

    struct Peer {
        conn: RustConnection,
        window: Window,
    }

    impl Peer {
        fn connect(display: &str) -> Self {
            let (conn, screen_num) =
                RustConnection::connect(Some(display)).expect("peer X11 connection");
            let root = conn.setup().roots[screen_num].root;
            let window = conn.generate_id().expect("peer window id");
            conn.create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .expect("peer window");
            conn.flush().expect("peer flush");
            Self { conn, window }
        }

        fn intern(&self, name: &str) -> Atom {
            self.conn
                .intern_atom(false, name.as_bytes())
                .unwrap()
                .reply()
                .unwrap()
                .atom
        }

        fn atom_name(&self, atom: Atom) -> String {
            String::from_utf8_lossy(&self.conn.get_atom_name(atom).unwrap().reply().unwrap().name)
                .into_owned()
        }

        fn claim(&self, selection: &str) {
            let atom = self.intern(selection);
            self.conn
                .set_selection_owner(self.window, atom, x11rb::CURRENT_TIME)
                .unwrap();
            self.conn.flush().unwrap();
        }

        fn owner(&self, selection: &str) -> Window {
            let atom = self.intern(selection);
            self.conn
                .get_selection_owner(atom)
                .unwrap()
                .reply()
                .unwrap()
                .owner
        }

        fn wait_notify(&self, selection: Atom, target: Atom) -> SelectionNotifyEvent {
            let deadline = Instant::now() + pipe_timeout();
            loop {
                while let Some(event) = self.conn.poll_for_event().expect("peer event") {
                    if let Event::SelectionNotify(notify) = event
                        && notify.requestor == self.window
                        && notify.selection == selection
                        && notify.target == target
                    {
                        return notify;
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for SelectionNotify"
                );
                let fd = self.conn.stream().as_fd();
                let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: 100_000_000,
                };
                let _ = poll(&mut fds, Some(&timeout));
            }
        }

        fn read_property(&self, property: Atom) -> Option<(Atom, u8, Vec<u8>)> {
            let mut offset_units: u32 = 0;
            let mut bytes = Vec::new();
            let mut type_atom = 0;
            let mut format = 0;
            loop {
                let reply = self
                    .conn
                    .get_property(
                        false,
                        self.window,
                        property,
                        AtomEnum::ANY,
                        offset_units,
                        PROPERTY_CHUNK_32_UNITS,
                    )
                    .unwrap()
                    .reply()
                    .unwrap();
                if reply.type_ == 0 || reply.format == 0 {
                    if offset_units == 0 {
                        return None;
                    }
                    break;
                }
                if offset_units == 0 {
                    type_atom = reply.type_;
                    format = reply.format;
                }
                bytes.extend_from_slice(&reply.value);
                if reply.bytes_after == 0 {
                    break;
                }
                offset_units += (reply.value.len() / 4) as u32;
            }
            let _ = self.conn.delete_property(self.window, property);
            let _ = self.conn.flush();
            Some((type_atom, format, bytes))
        }

        fn fetch(
            &self,
            selection: &str,
            target: &str,
        ) -> Result<Option<(String, u8, Vec<u8>)>, String> {
            let selection_atom = self.intern(selection);
            let target_atom = self.intern(target);
            let property = self.intern("_NEOMACS_TEST_SELECTION");
            let _ = self.conn.delete_property(self.window, property);
            self.conn
                .convert_selection(
                    self.window,
                    selection_atom,
                    target_atom,
                    property,
                    x11rb::CURRENT_TIME,
                )
                .map_err(|err| err.to_string())?;
            self.conn.flush().map_err(|err| err.to_string())?;
            let notify = self.wait_notify(selection_atom, target_atom);
            if notify.property == 0 {
                return Ok(None);
            }
            let Some((type_atom, format, bytes)) = self.read_property(property) else {
                return Ok(None);
            };
            Ok(Some((self.atom_name(type_atom), format, bytes)))
        }
    }

    fn text_entry(text: &str) -> SelectionOfferEntry {
        SelectionOfferEntry::new(
            SelectionTarget::from_known(KnownTarget::Utf8String),
            None,
            SelectionData::Bytes(SelectionBytes::new(text.as_bytes().to_vec())),
        )
    }

    fn png_entry(png: &[u8]) -> SelectionOfferEntry {
        SelectionOfferEntry::new(
            SelectionTarget::new("image/png").unwrap(),
            None,
            SelectionData::Bytes(SelectionBytes::new(png.to_vec())),
        )
    }

    fn atom_list(peer: &Peer, bytes: &[u8]) -> Vec<String> {
        bytes
            .chunks_exact(4)
            .map(|chunk| {
                peer.atom_name(u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            })
            .collect()
    }

    #[test]
    fn x11_owner_serves_targets_binary_mime_and_reports_selection_loss() {
        let xvfb = Xvfb::start();
        let (input_tx, input_rx) = crossbeam_channel::unbounded();
        let service = ClipboardService::for_x11_display(
            Some(&xvfb.display),
            SelectionRefreshClient::new(input_tx),
        )
        .expect("X11 clipboard service");
        let selection = SelectionName::clipboard();
        let png = [0x89u8, b'P', b'N', b'G', 13, 10, 26, 10];
        let offer =
            Arc::new(SelectionOfferData::new(vec![text_entry("héllo"), png_entry(&png)]).unwrap());
        set_selection(&service, &selection, Some(offer)).unwrap();
        assert_eq!(
            get_owner(&service, &selection).unwrap(),
            SelectionOwner::ThisProcess
        );
        assert_eq!(
            get_existence(&service, &selection).unwrap(),
            SelectionExistence::Present
        );

        let peer = Peer::connect(&xvfb.display);
        assert_ne!(peer.owner("CLIPBOARD"), 0);

        let (type_name, format, target_bytes) =
            peer.fetch("CLIPBOARD", "TARGETS").unwrap().unwrap();
        assert_eq!((type_name.as_str(), format), ("ATOM", 32));
        let targets = atom_list(&peer, &target_bytes);
        assert!(targets.contains(&"UTF8_STRING".to_owned()), "{targets:?}");
        assert!(targets.contains(&"image/png".to_owned()), "{targets:?}");

        let (type_name, format, timestamp_bytes) =
            peer.fetch("CLIPBOARD", "TIMESTAMP").unwrap().unwrap();
        assert_eq!((type_name.as_str(), format), ("INTEGER", 32));
        let timestamp = u32::from_ne_bytes(
            timestamp_bytes
                .try_into()
                .expect("TIMESTAMP property is one 32-bit value"),
        );
        assert_ne!(timestamp, 0, "TIMESTAMP must carry the server claim time");

        let (type_name, format, bytes) = peer.fetch("CLIPBOARD", "UTF8_STRING").unwrap().unwrap();
        assert_eq!((type_name.as_str(), format), ("UTF8_STRING", 8));
        assert_eq!(bytes, "héllo".as_bytes());

        let (type_name, format, bytes) = peer.fetch("CLIPBOARD", "image/png").unwrap().unwrap();
        assert_eq!((type_name.as_str(), format), ("image/png", 8));
        assert_eq!(bytes, png);

        peer.claim("CLIPBOARD");
        let lost = input_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("selection lost event");
        match lost {
            DisplayInputEvent::SelectionLost { selection, .. } => {
                assert!(selection.is_clipboard());
            }
            other => panic!("expected SelectionLost, got {other:?}"),
        }
        assert_eq!(
            get_owner(&service, &selection).unwrap(),
            SelectionOwner::OtherProcess
        );

        // A local disown only clears ownership this process actually holds.
        set_selection(&service, &selection, None).unwrap();
        assert_eq!(peer.owner("CLIPBOARD"), peer.window);

        set_selection(
            &service,
            &selection,
            Some(Arc::new(
                SelectionOfferData::new(vec![text_entry("again")]).unwrap(),
            )),
        )
        .unwrap();
        assert_eq!(
            get_owner(&service, &selection).unwrap(),
            SelectionOwner::ThisProcess
        );
        set_selection(&service, &selection, None).unwrap();
        assert_eq!(peer.owner("CLIPBOARD"), 0);
        assert_eq!(
            get_owner(&service, &selection).unwrap(),
            SelectionOwner::None
        );
        assert_eq!(
            get_existence(&service, &selection).unwrap(),
            SelectionExistence::Absent
        );
    }

    #[test]
    fn x11_dynamic_offer_reconverts_at_request_time() {
        let xvfb = Xvfb::start();
        let (input_tx, input_rx) = crossbeam_channel::unbounded();
        let refresher = SelectionRefreshClient::new(input_tx);
        let service =
            ClipboardService::for_x11_display(Some(&xvfb.display), refresher).expect("service");
        let selection = SelectionName::clipboard();
        let old_offer = SelectionOfferData::new(vec![text_entry("before")])
            .unwrap()
            .with_request_time(true);
        set_selection(&service, &selection, Some(Arc::new(old_offer))).unwrap();
        let peer = Peer::connect(&xvfb.display);
        let responder = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "no refresh request arrived");
                match input_rx.recv_timeout(remaining) {
                    Ok(DisplayInputEvent::SelectionRefreshRequest {
                        selection, reply, ..
                    }) => {
                        assert!(selection.is_clipboard());
                        let refreshed = SelectionOfferData::new(vec![text_entry("after")])
                            .unwrap()
                            .with_request_time(true);
                        reply.send(Some(Arc::new(refreshed))).unwrap();
                        return;
                    }
                    Ok(_) => continue,
                    Err(err) => panic!("refresh request wait failed: {err}"),
                }
            }
        });
        let (type_name, format, bytes) = peer.fetch("CLIPBOARD", "UTF8_STRING").unwrap().unwrap();
        assert_eq!((type_name.as_str(), format), ("UTF8_STRING", 8));
        assert_eq!(bytes, b"after");
        responder.join().unwrap();
    }

    #[test]
    fn stale_selection_clear_times_are_ignored() {
        assert!(selection_clear_is_stale(20, 19));
        assert!(!selection_clear_is_stale(20, 20));
        assert!(!selection_clear_is_stale(20, 21));
        assert!(!selection_clear_is_stale(20, 0));
        assert!(!selection_clear_is_stale(0xffff_fffe, 1));
        assert!(selection_clear_is_stale(1, 0xffff_fffe));
    }

    #[test]
    fn x11_reads_foreign_selection_targets_bytes_and_ownership() {
        let xvfb = Xvfb::start();
        let service = ClipboardService::for_x11_display(
            Some(&xvfb.display),
            SelectionRefreshClient::default(),
        )
        .expect("service");
        let peer = Peer::connect(&xvfb.display);
        let selection_atom = peer.intern("TEST_SELECTION");
        let targets_atom = peer.intern("TARGETS");
        let utf8_atom = peer.intern("UTF8_STRING");
        let png_atom = peer.intern("image/png");
        let png = vec![0x89u8, b'P', b'N', b'G'];
        peer.conn
            .set_selection_owner(peer.window, selection_atom, x11rb::CURRENT_TIME)
            .unwrap();
        peer.conn.flush().unwrap();

        let (stop_tx, stop_rx) = crossbeam_channel::bounded::<()>(1);
        let png_expected = png.clone();
        let handler = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                while let Some(event) = peer.conn.poll_for_event().expect("peer event") {
                    let Event::SelectionRequest(request) = event else {
                        continue;
                    };
                    let property = if request.property == 0 {
                        request.target
                    } else {
                        request.property
                    };
                    let (wire_type, format, data) = if request.target == targets_atom {
                        let atoms = [utf8_atom, png_atom];
                        let bytes: Vec<u8> =
                            atoms.iter().flat_map(|atom| atom.to_ne_bytes()).collect();
                        (peer.intern("ATOM"), 32u8, bytes)
                    } else if request.target == utf8_atom {
                        (utf8_atom, 8u8, b"foreign text".to_vec())
                    } else if request.target == png_atom {
                        (png_atom, 8u8, png.clone())
                    } else {
                        let notify = SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: request.time,
                            requestor: request.requestor,
                            selection: request.selection,
                            target: request.target,
                            property: x11rb::NONE,
                        };
                        let encoded: [u8; 32] = notify.into();
                        let _ = peer.conn.send_event(
                            false,
                            request.requestor,
                            EventMask::NO_EVENT,
                            encoded,
                        );
                        let _ = peer.conn.flush();
                        continue;
                    };
                    let item_count = match format {
                        8 => data.len() as u32,
                        32 => (data.len() / 4) as u32,
                        _ => 1,
                    };
                    peer.conn
                        .change_property(
                            PropMode::REPLACE,
                            request.requestor,
                            property,
                            wire_type,
                            format,
                            item_count,
                            &data,
                        )
                        .unwrap();
                    let notify = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: request.time,
                        requestor: request.requestor,
                        selection: request.selection,
                        target: request.target,
                        property,
                    };
                    let encoded: [u8; 32] = notify.into();
                    peer.conn
                        .send_event(false, request.requestor, EventMask::NO_EVENT, encoded)
                        .unwrap();
                    peer.conn.flush().unwrap();
                }
                if stop_rx.try_recv().is_ok() || Instant::now() >= deadline {
                    return;
                }
                let fd = peer.conn.stream().as_fd();
                let mut fds = [PollFd::new(&fd, PollFlags::IN)];
                let timeout = Timespec {
                    tv_sec: 0,
                    tv_nsec: 50_000_000,
                };
                let _ = poll(&mut fds, Some(&timeout));
            }
        });

        let selection = SelectionName::from_symbol_name("TEST_SELECTION").unwrap();
        assert_eq!(
            get_owner(&service, &selection).unwrap(),
            SelectionOwner::OtherProcess
        );
        assert_eq!(
            get_existence(&service, &selection).unwrap(),
            SelectionExistence::Present
        );

        let targets = get_selection(&service, &selection, ProtocolRequest::Targets).unwrap();
        let SelectionReply::Targets(targets) = targets else {
            panic!("expected TARGETS reply, got {targets:?}");
        };
        assert_eq!(
            targets.as_slice(),
            &[
                SelectionTarget::from_known(KnownTarget::Utf8String),
                SelectionTarget::new("image/png").unwrap(),
            ]
        );

        let utf8 = get_selection(
            &service,
            &selection,
            ProtocolRequest::Target(SelectionTarget::from_known(KnownTarget::Utf8String)),
        )
        .unwrap();
        let SelectionReply::Data(SelectionValue::Foreign { data, encoding }) = utf8 else {
            panic!("expected foreign UTF8 reply, got {utf8:?}");
        };
        assert_eq!(encoding, ForeignSelectionEncoding::Utf8);
        assert_eq!(
            data,
            SelectionData::Bytes(SelectionBytes::new(b"foreign text".to_vec()))
        );

        let png_reply = get_selection(
            &service,
            &selection,
            ProtocolRequest::Target(SelectionTarget::new("image/png").unwrap()),
        )
        .unwrap();
        let SelectionReply::Data(SelectionValue::Foreign { data, encoding }) = png_reply else {
            panic!("expected foreign image reply, got {png_reply:?}");
        };
        assert_eq!(encoding, ForeignSelectionEncoding::String);
        assert_eq!(
            data,
            SelectionData::Bytes(SelectionBytes::new(png_expected))
        );

        let _ = stop_tx.send(());
        handler.join().expect("peer handler");
    }
}
