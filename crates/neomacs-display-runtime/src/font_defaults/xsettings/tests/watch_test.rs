use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Window,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::parse::{XSetting, XSettingValue};
use super::{
    FONTCONFIG_TIMESTAMP, FontconfigChange, FontconfigTimestamp, ParseEnd, XSettings,
    XSettingsWatch,
};

fn settings(timestamp: Option<i32>) -> XSettings {
    XSettings {
        serial: 0,
        settings: timestamp
            .map(|value| XSetting {
                name: FONTCONFIG_TIMESTAMP.to_owned(),
                last_change_serial: 0,
                value: XSettingValue::Integer(value),
            })
            .into_iter()
            .collect(),
        end: ParseEnd::Complete,
    }
}

#[test]
fn the_first_timestamp_is_a_baseline_and_a_different_one_is_a_change() {
    let mut timestamp = FontconfigTimestamp::default();
    assert_eq!(
        timestamp.observe(&settings(None)),
        FontconfigChange::Unchanged
    );
    assert_eq!(
        timestamp.observe(&settings(Some(10))),
        FontconfigChange::Unchanged
    );
    assert_eq!(
        timestamp.observe(&settings(Some(10))),
        FontconfigChange::Unchanged
    );
    assert_eq!(
        timestamp.observe(&settings(Some(11))),
        FontconfigChange::Changed
    );
    assert_eq!(
        timestamp.observe(&settings(None)),
        FontconfigChange::Unchanged,
        "a manager without the setting announces nothing"
    );
    assert_eq!(
        timestamp.observe(&settings(Some(11))),
        FontconfigChange::Unchanged
    );
}

/// One little-endian integer setting, as a manager writes it.
fn property(timestamp: i32) -> Vec<u8> {
    let name = FONTCONFIG_TIMESTAMP.as_bytes();
    let mut bytes = vec![0, 0, 0, 0];
    bytes.extend(1_u32.to_le_bytes());
    bytes.extend(1_u32.to_le_bytes());
    bytes.extend([0, 0]);
    bytes.extend(u16::try_from(name.len()).unwrap().to_le_bytes());
    bytes.extend(name);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes.extend(0_u32.to_le_bytes());
    bytes.extend(timestamp.to_le_bytes());
    bytes
}

/// A settings manager on a private X server, driven by the test.
struct Manager {
    conn: RustConnection,
    root: Window,
    selection: u32,
    settings: u32,
    manager: u32,
}

impl Manager {
    fn connect(display: &str) -> Self {
        let (conn, screen) = RustConnection::connect(Some(display)).expect("manager connection");
        let root = conn.setup().roots[screen].root;
        let intern = |name: &[u8]| conn.intern_atom(false, name).unwrap().reply().unwrap().atom;
        let selection = intern(format!("_XSETTINGS_S{screen}").as_bytes());
        let settings = intern(b"_XSETTINGS_SETTINGS");
        let manager = intern(b"MANAGER");
        Self {
            conn,
            root,
            selection,
            settings,
            manager,
        }
    }

    /// Take the selection with a new owner window holding TIMESTAMP, and
    /// announce it as the specification asks.
    fn take_over(&self, timestamp: i32) -> Window {
        let owner = self.conn.generate_id().unwrap();
        self.conn
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                owner,
                self.root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )
            .unwrap();
        self.publish(owner, timestamp);
        self.conn
            .set_selection_owner(owner, self.selection, x11rb::CURRENT_TIME)
            .unwrap();
        let announce = ClientMessageEvent::new(
            32,
            self.root,
            self.manager,
            [x11rb::CURRENT_TIME, self.selection, owner, 0, 0],
        );
        self.conn
            .send_event(false, self.root, EventMask::STRUCTURE_NOTIFY, announce)
            .unwrap();
        self.conn.sync().unwrap();
        owner
    }

    fn publish(&self, owner: Window, timestamp: i32) {
        self.conn
            .change_property8(
                PropMode::REPLACE,
                owner,
                self.settings,
                self.settings,
                &property(timestamp),
            )
            .unwrap();
        self.conn.sync().unwrap();
    }
}

#[test]
fn the_watch_follows_property_changes_and_manager_replacement() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = neomacs_infra::display::start_xvfb(dir.path()).expect("Xvfb must start cleanly");
    let display = session
        .env()
        .iter()
        .find(|(key, _)| key == "DISPLAY")
        .map(|(_, value)| value.clone())
        .expect("DISPLAY");
    // SAFETY: nextest runs each unit test in a process of its own.
    unsafe {
        match session.env().iter().find(|(key, _)| key == "XAUTHORITY") {
            Some((_, value)) => std::env::set_var("XAUTHORITY", value),
            None => std::env::remove_var("XAUTHORITY"),
        }
    }

    let manager = Manager::connect(&display);
    let first = manager.take_over(1);

    let (reads, received) = crossbeam_channel::unbounded();
    let watch = XSettingsWatch::start(Some(&display), move |settings| {
        let _ = reads.send(settings.integer(FONTCONFIG_TIMESTAMP));
    })
    .expect("XSETTINGS watch");
    let next = || {
        received
            .recv_timeout(Duration::from_secs(10))
            .expect("the watch reads the settings")
    };
    assert_eq!(next(), Some(1), "the startup read");

    manager.publish(first, 2);
    assert_eq!(next(), Some(2), "a PropertyNotify rereads the property");

    manager.conn.destroy_window(first).unwrap();
    manager.conn.sync().unwrap();
    let second = manager.take_over(3);
    // The owner's DestroyNotify may already find the second manager, before
    // its MANAGER announcement; either way the read that follows is the new
    // manager's.
    let mut after_replacement = next();
    while after_replacement != Some(3) {
        after_replacement = next();
    }
    manager.publish(second, 4);
    // Both the DestroyNotify and the announcement may have reread 3.
    let mut latest = next();
    while latest == Some(3) {
        latest = next();
    }
    assert_eq!(latest, Some(4), "the watch follows the new manager");

    let stopping = std::time::Instant::now();
    drop(watch);
    assert!(
        stopping.elapsed() < Duration::from_secs(5),
        "Drop stops the worker promptly"
    );
}
