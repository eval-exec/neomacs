//! The X11 XSETTINGS client.
//!
//! GNU Emacs 31.1 follows the XSETTINGS manager on its X display
//! (`src/xsettings.c`): `get_prop_window` (`:547-563`) finds the owner of
//! `_XSETTINGS_S<screen>` and selects `PropertyChangeMask |
//! StructureNotifyMask` on it, and `xft_settings_event` (`:1046-1087`)
//! looks the owner up again on its `DestroyNotify` or on a root `MANAGER`
//! client message for that selection, and rereads `_XSETTINGS_SETTINGS` on a
//! `PropertyNotify` of it. This module runs that protocol on a connection
//! of its own, on one worker thread, and hands every successful read to a
//! consumer.
//!
//! The one consumer today is [`FontconfigTimestamp`]: settings daemons that
//! watch Fontconfig's files publish `Fontconfig/Timestamp`
//! (gnome-settings-daemon's xsettings plugin, xfsettingsd), and GTK maps it
//! to `gtk-fontconfig-timestamp` to recheck Fontconfig. Neomacs forwards a
//! change to the native catalog monitor, which rescans at once instead of
//! on its `<rescan>` schedule. GNU itself reads no `Fontconfig/` setting.

mod parse;

pub(crate) use parse::{ParseEnd, XSettings};

use std::sync::Arc;
use std::thread::JoinHandle;

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, CreateWindowAux,
    EventMask, Property, PropertyNotifyEvent, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

/// The `Fontconfig/Timestamp` setting GTK reads as `gtk-fontconfig-timestamp`.
pub(crate) const FONTCONFIG_TIMESTAMP: &str = "Fontconfig/Timestamp";

/// Whether a read announces a Fontconfig change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FontconfigChange {
    Unchanged,
    Changed,
}

/// Follows `Fontconfig/Timestamp` across reads. The first value seen is the
/// baseline; afterwards a different value is a change. A manager without
/// the setting announces nothing.
#[derive(Debug, Default)]
pub(crate) struct FontconfigTimestamp {
    last: Option<i32>,
}

impl FontconfigTimestamp {
    pub(crate) fn observe(&mut self, settings: &XSettings) -> FontconfigChange {
        let Some(current) = settings.integer(FONTCONFIG_TIMESTAMP) else {
            return FontconfigChange::Unchanged;
        };
        match self.last.replace(current) {
            Some(previous) if previous != current => FontconfigChange::Changed,
            Some(_) | None => FontconfigChange::Unchanged,
        }
    }
}

struct Atoms {
    selection: Atom,
    settings: Atom,
    manager: Atom,
    stop: Atom,
}

impl Atoms {
    fn intern(conn: &RustConnection, screen: usize) -> Result<Self, x11rb::errors::ReplyError> {
        let selection = format!("_XSETTINGS_S{screen}");
        let selection = conn.intern_atom(false, selection.as_bytes())?;
        let settings = conn.intern_atom(false, b"_XSETTINGS_SETTINGS")?;
        let manager = conn.intern_atom(false, b"MANAGER")?;
        let stop = conn.intern_atom(false, b"_NEOMACS_XSETTINGS_STOP")?;
        Ok(Self {
            selection: selection.reply()?.atom,
            settings: settings.reply()?.atom,
            manager: manager.reply()?.atom,
            stop: stop.reply()?.atom,
        })
    }
}

/// The worker's view of the settings manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Manager {
    Absent,
    Owner(Window),
}

/// What an event asks the worker to do.
enum Step {
    Ignore,
    FindManager,
    Read,
    Stop,
}

struct Worker {
    conn: Arc<RustConnection>,
    root: Window,
    wake: Window,
    atoms: Atoms,
    manager: Manager,
}

impl Worker {
    /// GNU `get_prop_window`: the owner lookup and its event selection run
    /// under a server grab, so the owner cannot vanish in between.
    fn find_manager(&mut self) -> Result<(), x11rb::errors::ReplyError> {
        self.conn.grab_server()?;
        let owner = self
            .conn
            .get_selection_owner(self.atoms.selection)?
            .reply()
            .map(|reply| reply.owner);
        let selected = match owner {
            Ok(owner) if owner != x11rb::NONE => self
                .conn
                .change_window_attributes(
                    owner,
                    &ChangeWindowAttributesAux::new()
                        .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
                )
                .map(|_| Manager::Owner(owner)),
            Ok(_) => Ok(Manager::Absent),
            Err(error) => {
                self.conn.ungrab_server()?;
                return Err(error);
            }
        };
        self.conn.ungrab_server()?;
        self.conn.flush()?;
        self.manager = selected?;
        Ok(())
    }

    /// GNU `read_settings`: the whole property, of its own type.
    fn read(&self) -> Option<XSettings> {
        let Manager::Owner(owner) = self.manager else {
            return None;
        };
        let reply = self
            .conn
            .get_property(
                false,
                owner,
                self.atoms.settings,
                self.atoms.settings,
                0,
                u32::MAX,
            )
            .ok()?
            .reply()
            .ok()?;
        (reply.type_ == self.atoms.settings && reply.format == 8)
            .then(|| parse::parse(&reply.value))
    }

    fn step(&self, event: &Event) -> Step {
        match event {
            Event::DestroyNotify(destroyed) if self.manager == Manager::Owner(destroyed.window) => {
                Step::FindManager
            }
            Event::ClientMessage(message) if message.window == self.wake => {
                if message.type_ == self.atoms.stop {
                    Step::Stop
                } else {
                    Step::Ignore
                }
            }
            Event::ClientMessage(message)
                if message.type_ == self.atoms.manager
                    && message.window == self.root
                    && message.data.as_data32()[1] == self.atoms.selection =>
            {
                Step::FindManager
            }
            Event::PropertyNotify(PropertyNotifyEvent {
                window,
                atom,
                state,
                ..
            }) if *state == Property::NEW_VALUE
                && self.manager == Manager::Owner(*window)
                && *atom == self.atoms.settings =>
            {
                Step::Read
            }
            _ => Step::Ignore,
        }
    }

    fn run(mut self, mut consume: impl FnMut(&XSettings)) {
        let mut deliver = |worker: &Self| {
            if let Some(settings) = worker.read() {
                if settings.end != ParseEnd::Complete {
                    tracing::debug!(target: "xsettings", end = ?settings.end, "XSETTINGS property ended early");
                }
                consume(&settings);
            }
        };
        if self.find_manager().is_ok() {
            deliver(&self);
        }
        loop {
            let event = match self.conn.wait_for_event() {
                Ok(event) => event,
                Err(error) => {
                    tracing::warn!(target: "xsettings", %error, "XSETTINGS connection closed");
                    return;
                }
            };
            match self.step(&event) {
                Step::Ignore => {}
                Step::Stop => return,
                Step::Read => deliver(&self),
                Step::FindManager => {
                    self.manager = Manager::Absent;
                    match self.find_manager() {
                        Ok(()) => deliver(&self),
                        Err(error) => {
                            tracing::warn!(target: "xsettings", %error, "XSETTINGS manager lookup failed");
                        }
                    }
                }
            }
        }
    }
}

/// A running XSETTINGS client. Dropping it stops and joins the worker.
pub(crate) struct XSettingsWatch {
    conn: Arc<RustConnection>,
    wake: Window,
    stop: Atom,
    worker: Option<JoinHandle<()>>,
}

impl XSettingsWatch {
    /// Follow the XSETTINGS manager of DISPLAY (`$DISPLAY` when `None`) and
    /// hand each read to CONSUME on the worker thread.
    pub(crate) fn start(
        display: Option<&str>,
        consume: impl FnMut(&XSettings) + Send + 'static,
    ) -> Result<Self, XSettingsError> {
        let (conn, screen) = RustConnection::connect(display)?;
        let conn = Arc::new(conn);
        let root = conn
            .setup()
            .roots
            .get(screen)
            .ok_or(XSettingsError::NoScreen(screen))?
            .root;
        let atoms = Atoms::intern(&conn, screen)?;
        // GNU `init_xsettings`: a manager announces itself to root clients
        // selecting StructureNotify.
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
        )?;
        // An unmapped window of this client's own, so Drop can wake the
        // worker out of its blocking wait.
        let wake = conn.generate_id()?;
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            wake,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?;
        conn.flush()?;
        let stop = atoms.stop;
        let worker = Worker {
            conn: Arc::clone(&conn),
            root,
            wake,
            atoms,
            manager: Manager::Absent,
        };
        let worker = std::thread::Builder::new()
            .name("xsettings".into())
            .spawn(move || worker.run(consume))?;
        Ok(Self {
            conn,
            wake,
            stop,
            worker: Some(worker),
        })
    }

    /// Forward `Fontconfig/Timestamp` changes to the native catalog monitor.
    pub(crate) fn forward_fontconfig_changes(
        display: Option<&str>,
    ) -> Result<Self, XSettingsError> {
        let mut timestamp = FontconfigTimestamp::default();
        Self::start(display, move |settings| {
            if timestamp.observe(settings) == FontconfigChange::Changed {
                neomacs_font_materializer::native_catalog::native_catalog().request_rescan();
            }
        })
    }
}

impl Drop for XSettingsWatch {
    fn drop(&mut self) {
        let message = ClientMessageEvent::new(32, self.wake, self.stop, [0_u32; 5]);
        let sent = self
            .conn
            .send_event(false, self.wake, EventMask::NO_EVENT, message)
            .and_then(|_| self.conn.flush());
        if let Err(error) = sent {
            // The connection is gone, so the worker's wait has failed too.
            tracing::debug!(target: "xsettings", %error, "XSETTINGS stop message not sent");
        }
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!(target: "xsettings", "XSETTINGS worker panicked");
        }
        let _ = self.conn.destroy_window(self.wake);
        let _ = self.conn.flush();
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum XSettingsError {
    #[error("cannot connect to the X display: {0}")]
    Connect(#[from] x11rb::errors::ConnectError),
    #[error("the X display has no screen {0}")]
    NoScreen(usize),
    #[error("X request failed: {0}")]
    Reply(#[from] x11rb::errors::ReplyError),
    #[error("X connection failed: {0}")]
    Connection(#[from] x11rb::errors::ConnectionError),
    #[error("X resource id unavailable: {0}")]
    Id(#[from] x11rb::errors::ReplyOrIdError),
    #[error("cannot start the XSETTINGS worker: {0}")]
    Thread(#[from] std::io::Error),
}

#[cfg(test)]
#[path = "tests/watch_test.rs"]
mod tests;
