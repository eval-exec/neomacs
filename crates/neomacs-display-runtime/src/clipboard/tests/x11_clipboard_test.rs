use super::*;
use neomacs_display_protocol::ForeignSelectionEncoding;

#[test]
fn x11_timestamp_comparison_handles_normal_equality_and_wraparound() {
    assert!(x11_time_before(100, 200));
    assert!(!x11_time_before(200, 100));
    assert!(!x11_time_before(200, 200));
    // 32-bit millisecond wraparound (49.7-day boundary).
    assert!(x11_time_before(u32::MAX - 5, 10));
    assert!(!x11_time_before(10, u32::MAX - 5));
}

#[test]
fn owned_selection_table_enforces_selection_clear_and_request_timestamp_guards() {
    let mut table = OwnedSelectionTable::default();
    table.record_own(ClipboardSelection::Clipboard, Arc::from("clip-v1"), 1_000);
    table.record_own(ClipboardSelection::Primary, Arc::from("prim-v1"), 1_500);

    // Stale SelectionClear (before acquired_time) is ignored (GNU xselect.c:1342-1344).
    assert!(!table.on_selection_clear(ClipboardSelection::Clipboard, 999));
    assert_eq!(
        table.get(ClipboardSelection::Clipboard).map(|e| &*e.text),
        Some("clip-v1")
    );

    // Request predating our acquisition is declined (GNU xselect.c:1162-1164).
    assert!(
        table
            .lookup_for_request(ClipboardSelection::Clipboard, 999)
            .is_none()
    );
    // Request at exact acquired_time, after acquired_time, or CurrentTime succeeds.
    assert_eq!(
        table
            .lookup_for_request(ClipboardSelection::Clipboard, 1_000)
            .map(|e| &*e.text),
        Some("clip-v1")
    );
    assert_eq!(
        table
            .lookup_for_request(ClipboardSelection::Clipboard, 1_050)
            .map(|e| &*e.text),
        Some("clip-v1")
    );
    assert_eq!(
        table
            .lookup_for_request(ClipboardSelection::Clipboard, CURRENT_TIME)
            .map(|e| &*e.text),
        Some("clip-v1")
    );

    // SelectionClear at exact acquired_time clears CLIPBOARD without affecting PRIMARY.
    assert!(table.on_selection_clear(ClipboardSelection::Clipboard, 1_000));
    assert!(table.get(ClipboardSelection::Clipboard).is_none());
    assert_eq!(
        table.get(ClipboardSelection::Primary).map(|e| &*e.text),
        Some("prim-v1")
    );

    // Re-acquire after wraparound; stale clear from before wraparound is ignored.
    table.record_own(ClipboardSelection::Clipboard, Arc::from("clip-v2"), 20);
    assert!(!table.on_selection_clear(ClipboardSelection::Clipboard, u32::MAX - 5));
    assert_eq!(
        table.get(ClipboardSelection::Clipboard).map(|e| &*e.text),
        Some("clip-v2")
    );
    // CurrentTime clear always clears.
    assert!(table.on_selection_clear(ClipboardSelection::Clipboard, CURRENT_TIME));
    assert!(table.get(ClipboardSelection::Clipboard).is_none());
}

#[test]
fn tag_foreign_bytes_matches_gnu_xselect_actual_type_contract() {
    let utf8_atom = 400;
    let text_plain_utf8_atom = 401;
    let string_atom: Atom = AtomEnum::STRING.into();
    let text_atom = 402;
    let text_plain_atom = 403;

    assert_eq!(
        tag_foreign_bytes(
            utf8_atom,
            utf8_atom,
            text_plain_utf8_atom,
            b"a\r\nb".to_vec()
        ),
        SelectionValue::ForeignBytes {
            bytes: b"a\r\nb".to_vec(),
            encoding: ForeignSelectionEncoding::Utf8,
        }
    );
    assert_eq!(
        tag_foreign_bytes(
            text_plain_utf8_atom,
            utf8_atom,
            text_plain_utf8_atom,
            b"a\r\nb".to_vec()
        ),
        SelectionValue::ForeignBytes {
            bytes: b"a\r\nb".to_vec(),
            encoding: ForeignSelectionEncoding::Utf8,
        }
    );
    for legacy in [string_atom, text_atom, text_plain_atom] {
        assert_eq!(
            tag_foreign_bytes(legacy, utf8_atom, text_plain_utf8_atom, b"a\r\nb".to_vec()),
            SelectionValue::ForeignBytes {
                bytes: b"a\r\nb".to_vec(),
                encoding: ForeignSelectionEncoding::String,
            }
        );
    }
}

#[test]
fn encode_latin1_bytes_maps_iso8859_1_and_replaces_non_latin1() {
    assert_eq!(
        encode_latin1_bytes("h\u{00e9}llo\r\n\u{20ac}"),
        vec![b'h', 0xe9, b'l', b'l', b'o', b'\r', b'\n', b'?']
    );
}

struct PrivateXvfb {
    child: std::process::Child,
    display: String,
}

impl PrivateXvfb {
    fn start() -> Option<Self> {
        use std::io::BufRead;
        use std::os::fd::AsRawFd;
        use std::process::{Command, Stdio};

        let (read_end, write_end) = std::io::pipe().ok()?;
        let write_fd = write_end.as_raw_fd();
        // Clear FD_CLOEXEC on `write_fd` so Xvfb inherits `-displayfd`.
        let flags = rustix::io::fcntl_getfd(write_end.as_fd()).ok()?;
        rustix::io::fcntl_setfd(write_end.as_fd(), flags - rustix::io::FdFlags::CLOEXEC).ok()?;

        let mut child = match Command::new("Xvfb")
            .args([
                "-displayfd",
                &write_fd.to_string(),
                "-screen",
                "0",
                "640x480x24",
                "-nolisten",
                "tcp",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => return None,
        };
        drop(write_end);

        let mut reader = std::io::BufReader::new(read_end);
        let mut line = String::new();
        if reader.read_line(&mut line).ok().unwrap_or(0) == 0 {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        let num = line.trim();
        if num.is_empty() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        Some(Self {
            child,
            display: format!(":{num}"),
        })
    }
}

impl Drop for PrivateXvfb {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn x11_client_round_trips_own_foreign_primary_disown_and_legacy_string_on_xvfb() {
    let Some(xvfb) = PrivateXvfb::start() else {
        panic!("Xvfb is required for live X11 clipboard protocol test");
    };
    let client_a = X11ClipboardClient::connect(Some(&xvfb.display)).expect("connect client A");
    let client_b = X11ClipboardClient::connect(Some(&xvfb.display)).expect("connect client B");

    // Initially vacant on both CLIPBOARD and PRIMARY.
    assert_eq!(
        client_a.owner(ClipboardSelection::Clipboard).unwrap(),
        SelectionOwner::None
    );
    assert_eq!(
        client_a.load(ClipboardSelection::Clipboard).unwrap(),
        TextRead::NoSelection
    );

    // Client A owns CLIPBOARD with raw CRLF: own read is verbatim `Decoded`,
    // foreign read from Client B arrives as raw UTF-8 `ForeignBytes` without
    // CR/LF rewriting.
    client_a
        .store(
            ClipboardSelection::Clipboard,
            Some("h\u{00e9}llo\r\nworld\r\n".to_owned()),
        )
        .unwrap();
    assert_eq!(
        client_a.owner(ClipboardSelection::Clipboard).unwrap(),
        SelectionOwner::ThisProcess
    );
    assert_eq!(
        client_b.owner(ClipboardSelection::Clipboard).unwrap(),
        SelectionOwner::OtherProcess
    );
    assert_eq!(
        client_a.load(ClipboardSelection::Clipboard).unwrap(),
        TextRead::Text(SelectionValue::Decoded(
            "h\u{00e9}llo\r\nworld\r\n".to_owned()
        ))
    );
    assert_eq!(
        client_b.load(ClipboardSelection::Clipboard).unwrap(),
        TextRead::Text(SelectionValue::ForeignBytes {
            bytes: "h\u{00e9}llo\r\nworld\r\n".as_bytes().to_vec(),
            encoding: ForeignSelectionEncoding::Utf8,
        })
    );

    // PRIMARY stays independent of CLIPBOARD.
    assert_eq!(
        client_a.owner(ClipboardSelection::Primary).unwrap(),
        SelectionOwner::None
    );
    client_b
        .store(ClipboardSelection::Primary, Some("prim\r\nline".to_owned()))
        .unwrap();
    assert_eq!(
        client_a.owner(ClipboardSelection::Primary).unwrap(),
        SelectionOwner::OtherProcess
    );
    assert_eq!(
        client_b.owner(ClipboardSelection::Primary).unwrap(),
        SelectionOwner::ThisProcess
    );
    assert_eq!(
        client_a.load(ClipboardSelection::Primary).unwrap(),
        TextRead::Text(SelectionValue::ForeignBytes {
            bytes: b"prim\r\nline".to_vec(),
            encoding: ForeignSelectionEncoding::Utf8,
        })
    );

    // Disown from a non-owner (Client A trying to disown Client B's PRIMARY)
    // must NOT clobber Client B's selection (GNU xselect.c:2686).
    client_a.store(ClipboardSelection::Primary, None).unwrap();
    assert_eq!(
        client_b.owner(ClipboardSelection::Primary).unwrap(),
        SelectionOwner::ThisProcess
    );

    // Client B taking over CLIPBOARD sends SelectionClear to Client A.
    client_b
        .store(ClipboardSelection::Clipboard, Some("taken".to_owned()))
        .unwrap();
    assert_eq!(
        client_a.owner(ClipboardSelection::Clipboard).unwrap(),
        SelectionOwner::OtherProcess
    );
    assert_eq!(
        client_a.load(ClipboardSelection::Clipboard).unwrap(),
        TextRead::Text(SelectionValue::ForeignBytes {
            bytes: b"taken".to_vec(),
            encoding: ForeignSelectionEncoding::Utf8,
        })
    );

    // Owner disowning clears the selection to None.
    client_b.store(ClipboardSelection::Clipboard, None).unwrap();
    assert_eq!(
        client_b.owner(ClipboardSelection::Clipboard).unwrap(),
        SelectionOwner::None
    );
    assert_eq!(
        client_a.load(ClipboardSelection::Clipboard).unwrap(),
        TextRead::NoSelection
    );

    // Raw X11 peer serving ONLY legacy STRING (declining UTF8_STRING / TEXT):
    // Client A falls back to STRING and tags the bytes `ForeignSelectionEncoding::String`.
    let display = xvfb.display.clone();
    let (ready_tx, ready_rx) = crossbeam_channel::bounded::<()>(1);
    let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(1);
    let peer = std::thread::spawn(move || {
        let (conn, screen_num) = RustConnection::connect(Some(&display)).unwrap();
        let root = conn.setup().roots[screen_num].root;
        let atoms = X11Atoms::intern(&conn).unwrap();
        let win = conn.generate_id().unwrap();
        conn.create_window(
            0,
            win,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap();
        conn.set_selection_owner(win, atoms.clipboard, CURRENT_TIME)
            .unwrap();
        conn.flush().unwrap();
        ready_tx.send(()).unwrap();

        while done_rx.try_recv().is_err() {
            while let Ok(Some(event)) = conn.poll_for_event() {
                if let Event::SelectionRequest(req) = event {
                    let prop = if req.target == atoms.string {
                        let dest = if req.property == NONE {
                            req.target
                        } else {
                            req.property
                        };
                        conn.change_property8(
                            PropMode::REPLACE,
                            req.requestor,
                            dest,
                            atoms.string,
                            b"legacy\r\nstring",
                        )
                        .unwrap();
                        dest
                    } else {
                        NONE
                    };
                    let notify = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: req.time,
                        requestor: req.requestor,
                        selection: req.selection,
                        target: req.target,
                        property: prop,
                    };
                    conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)
                        .unwrap();
                    conn.flush().unwrap();
                }
            }
            let ts = Timespec {
                tv_sec: 0,
                tv_nsec: 20_000_000,
            };
            let mut fds = [PollFd::new(conn.stream(), PollFlags::IN)];
            let _ = poll(&mut fds, Some(&ts));
        }
    });
    ready_rx.recv().unwrap();
    assert_eq!(
        client_a.load(ClipboardSelection::Clipboard).unwrap(),
        TextRead::Text(SelectionValue::ForeignBytes {
            bytes: b"legacy\r\nstring".to_vec(),
            encoding: ForeignSelectionEncoding::String,
        })
    );
    done_tx.send(()).unwrap();
    peer.join().unwrap();
}
