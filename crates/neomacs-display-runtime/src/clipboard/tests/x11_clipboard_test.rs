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

#[test]
fn incr_chunk_size_clamps_safely_within_server_limits() {
    assert_eq!(compute_incr_chunk_size(4096), MIN_INCR_CHUNK_BYTES);
    assert_eq!(compute_incr_chunk_size(262_140), 65_535);
    assert_eq!(
        compute_incr_chunk_size(16 * 1024 * 1024),
        MAX_INCR_CHUNK_BYTES
    );
}

#[test]
fn multiple_pair_parsing_rejects_odd_or_oversized_atom_lists() {
    assert_eq!(parse_multiple_pairs(&[]), Some(vec![]));
    assert_eq!(
        parse_multiple_pairs(&[10, 20, 30, 40]),
        Some(vec![(10, 20), (30, 40)])
    );
    assert_eq!(parse_multiple_pairs(&[10, 20, 30]), None);
    let too_many: Vec<u32> = (0..((MAX_MULTIPLE_PAIRS + 1) * 2) as u32).collect();
    assert_eq!(parse_multiple_pairs(&too_many), None);
}

fn wait_for_selection_notify(
    conn: &RustConnection,
    win: Window,
    target: Atom,
    timeout: Duration,
) -> SelectionNotifyEvent {
    let deadline = Instant::now() + timeout;
    loop {
        while let Ok(Some(event)) = conn.poll_for_event() {
            if let Event::SelectionNotify(ev) = event
                && ev.requestor == win
                && ev.target == target
            {
                return ev;
            }
        }
        let now = Instant::now();
        assert!(now < deadline, "timed out waiting for SelectionNotify");
        let remaining = deadline.saturating_duration_since(now);
        let ts = Timespec {
            tv_sec: remaining.as_secs() as i64,
            tv_nsec: remaining.subsec_nanos() as i64,
        };
        let mut fds = [PollFd::new(conn.stream(), PollFlags::IN)];
        let _ = poll(&mut fds, Some(&ts));
    }
}

#[test]
fn x11_client_serves_targets_timestamp_and_multiple_on_xvfb() {
    let Some(xvfb) = PrivateXvfb::start() else {
        panic!("Xvfb is required for live X11 clipboard protocol test");
    };
    let client = X11ClipboardClient::connect(Some(&xvfb.display)).expect("connect client");
    client
        .store(
            ClipboardSelection::Clipboard,
            Some("multi\r\nvalue".to_owned()),
        )
        .unwrap();

    let (conn, screen_num) = RustConnection::connect(Some(&xvfb.display)).unwrap();
    let root = conn.setup().roots[screen_num].root;
    let atoms = X11Atoms::intern(&conn).unwrap();
    let req_win = conn.generate_id().unwrap();
    conn.create_window(
        0,
        req_win,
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
    .unwrap();

    let prop_targets = conn
        .intern_atom(false, b"TEST_TARGETS")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let prop_ts = conn
        .intern_atom(false, b"TEST_TS")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let prop_multi = conn
        .intern_atom(false, b"TEST_MULTI")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let prop_utf8 = conn
        .intern_atom(false, b"TEST_M_UTF8")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let prop_bad = conn
        .intern_atom(false, b"TEST_M_BAD")
        .unwrap()
        .reply()
        .unwrap()
        .atom;
    let bogus_target = conn
        .intern_atom(false, b"IMAGE_BOGUS_TEST")
        .unwrap()
        .reply()
        .unwrap()
        .atom;

    // 1. TARGETS
    conn.convert_selection(
        req_win,
        atoms.clipboard,
        atoms.targets,
        prop_targets,
        CURRENT_TIME,
    )
    .unwrap();
    conn.flush().unwrap();
    let ev = wait_for_selection_notify(&conn, req_win, atoms.targets, Duration::from_secs(3));
    assert_eq!(ev.property, prop_targets);
    let reply = conn
        .get_property(true, req_win, prop_targets, AtomEnum::ANY, 0, 64)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(reply.type_, atoms.atom);
    let advertised: Vec<u32> = reply.value32().unwrap().collect();
    assert!(advertised.contains(&atoms.targets));
    assert!(advertised.contains(&atoms.timestamp));
    assert!(advertised.contains(&atoms.multiple));
    assert!(advertised.contains(&atoms.utf8_string));
    assert!(advertised.contains(&atoms.string));

    // 2. TIMESTAMP (must be a real non-zero X11 server timestamp)
    conn.convert_selection(
        req_win,
        atoms.clipboard,
        atoms.timestamp,
        prop_ts,
        CURRENT_TIME,
    )
    .unwrap();
    conn.flush().unwrap();
    let ev = wait_for_selection_notify(&conn, req_win, atoms.timestamp, Duration::from_secs(3));
    assert_eq!(ev.property, prop_ts);
    let reply = conn
        .get_property(true, req_win, prop_ts, AtomEnum::ANY, 0, 4)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(reply.type_, atoms.integer);
    let ts_vals: Vec<u32> = reply.value32().unwrap().collect();
    assert_eq!(ts_vals.len(), 1);
    assert_ne!(
        ts_vals[0], CURRENT_TIME,
        "acquired timestamp must be a real server time"
    );

    // 3. MULTIPLE combining valid UTF8_STRING, valid TIMESTAMP, and unsupported target
    conn.change_property32(
        PropMode::REPLACE,
        req_win,
        prop_multi,
        atoms.atom_pair,
        &[
            atoms.utf8_string,
            prop_utf8,
            atoms.timestamp,
            prop_ts,
            bogus_target,
            prop_bad,
        ],
    )
    .unwrap();
    conn.convert_selection(
        req_win,
        atoms.clipboard,
        atoms.multiple,
        prop_multi,
        CURRENT_TIME,
    )
    .unwrap();
    conn.flush().unwrap();
    let ev = wait_for_selection_notify(&conn, req_win, atoms.multiple, Duration::from_secs(3));
    assert_eq!(ev.property, prop_multi);

    let pairs_reply = conn
        .get_property(true, req_win, prop_multi, AtomEnum::ANY, 0, 16)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(pairs_reply.type_, atoms.atom_pair);
    let pairs: Vec<u32> = pairs_reply.value32().unwrap().collect();
    assert_eq!(
        pairs,
        vec![
            atoms.utf8_string,
            prop_utf8,
            atoms.timestamp,
            prop_ts,
            bogus_target,
            NONE,
        ]
    );
    let utf8_reply = conn
        .get_property(true, req_win, prop_utf8, AtomEnum::ANY, 0, 1024)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(utf8_reply.type_, atoms.utf8_string);
    assert_eq!(utf8_reply.value, b"multi\r\nvalue");
    let ts_reply = conn
        .get_property(true, req_win, prop_ts, AtomEnum::ANY, 0, 4)
        .unwrap()
        .reply()
        .unwrap();
    assert_eq!(ts_reply.value32().unwrap().collect::<Vec<u32>>(), ts_vals);
}

#[test]
fn x11_client_bidirectional_incr_bad_window_and_reentrant_request_on_xvfb() {
    let Some(xvfb) = PrivateXvfb::start() else {
        panic!("Xvfb is required for live X11 clipboard protocol test");
    };
    let client_a = X11ClipboardClient::connect(Some(&xvfb.display)).expect("connect client A");
    let client_b = X11ClipboardClient::connect(Some(&xvfb.display)).expect("connect client B");

    // 1. Bidirectional INCR: 320 KiB UTF-8 + CRLF payload (> 256 KiB MAX_INCR_CHUNK_BYTES)
    //    forces multi-chunk outbound INCR from Client A and inbound INCR into Client B.
    let unit = "line-h\u{00e9}llo-0123456789\r\n";
    let large_payload = unit.repeat((320 * 1024 / unit.len()) + 1);
    assert!(large_payload.len() > MAX_INCR_CHUNK_BYTES);

    client_a
        .store(ClipboardSelection::Clipboard, Some(large_payload.clone()))
        .unwrap();
    let received = client_b.load(ClipboardSelection::Clipboard).unwrap();
    assert_eq!(
        received,
        TextRead::Text(SelectionValue::ForeignBytes {
            bytes: large_payload.as_bytes().to_vec(),
            encoding: ForeignSelectionEncoding::Utf8,
        })
    );

    // 2. Requestor destroys its window mid-INCR -> BadWindow cleanup leaves Client A healthy.
    {
        let (conn, screen_num) = RustConnection::connect(Some(&xvfb.display)).unwrap();
        let root = conn.setup().roots[screen_num].root;
        let atoms = X11Atoms::intern(&conn).unwrap();
        let doomed_win = conn.generate_id().unwrap();
        conn.create_window(
            0,
            doomed_win,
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
        .unwrap();
        let prop = conn
            .intern_atom(false, b"DOOMED_INCR")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        conn.convert_selection(
            doomed_win,
            atoms.clipboard,
            atoms.utf8_string,
            prop,
            CURRENT_TIME,
        )
        .unwrap();
        conn.flush().unwrap();
        let ev =
            wait_for_selection_notify(&conn, doomed_win, atoms.utf8_string, Duration::from_secs(3));
        assert_eq!(ev.property, prop);
        let init = conn
            .get_property(true, doomed_win, prop, AtomEnum::ANY, 0, 4)
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(
            init.type_, atoms.incr,
            "large payload must start an INCR transfer"
        );
        // Destroy the requestor window mid-transfer without draining chunks.
        conn.destroy_window(doomed_win).unwrap();
        conn.flush().unwrap();
    }
    // Client A must still serve subsequent reads cleanly.
    assert_eq!(
        client_b.load(ClipboardSelection::Clipboard).unwrap(),
        TextRead::Text(SelectionValue::ForeignBytes {
            bytes: large_payload.as_bytes().to_vec(),
            encoding: ForeignSelectionEncoding::Utf8,
        })
    );

    // 3. Re-entrant no-deadlock test: Client A owns PRIMARY and calls Load(CLIPBOARD)
    //    against a foreign peer that refuses to reply to CLIPBOARD until it first
    //    reads Client A's PRIMARY over X11.
    client_a
        .store(
            ClipboardSelection::Primary,
            Some("reentrant-primary\r\n".to_owned()),
        )
        .unwrap();

    let display = xvfb.display.clone();
    let (ready_tx, ready_rx) = crossbeam_channel::bounded::<()>(1);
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
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .unwrap();
        let nested_prop = conn
            .intern_atom(false, b"REENTRANT_PRIMARY")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        conn.set_selection_owner(win, atoms.clipboard, CURRENT_TIME)
            .unwrap();
        conn.flush().unwrap();
        ready_tx.send(()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(4);
        let mut pending_clip_req: Option<SelectionRequestEvent> = None;
        loop {
            while let Ok(Some(event)) = conn.poll_for_event() {
                match event {
                    Event::SelectionRequest(req) if req.selection == atoms.clipboard => {
                        // Hold Client A's CLIPBOARD request and first request Client A's PRIMARY!
                        pending_clip_req = Some(req);
                        conn.convert_selection(
                            win,
                            atoms.primary,
                            atoms.utf8_string,
                            nested_prop,
                            CURRENT_TIME,
                        )
                        .unwrap();
                        conn.flush().unwrap();
                    }
                    Event::SelectionNotify(ev)
                        if ev.requestor == win && ev.selection == atoms.primary =>
                    {
                        assert_eq!(ev.property, nested_prop);
                        let prim = conn
                            .get_property(true, win, nested_prop, AtomEnum::ANY, 0, 1024)
                            .unwrap()
                            .reply()
                            .unwrap();
                        let req = pending_clip_req.take().expect("pending CLIPBOARD request");
                        let dest = if req.property == NONE {
                            req.target
                        } else {
                            req.property
                        };
                        let mut reply_bytes = b"got-primary:".to_vec();
                        reply_bytes.extend_from_slice(&prim.value);
                        conn.change_property8(
                            PropMode::REPLACE,
                            req.requestor,
                            dest,
                            atoms.utf8_string,
                            &reply_bytes,
                        )
                        .unwrap();
                        let notify = SelectionNotifyEvent {
                            response_type: SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: req.time,
                            requestor: req.requestor,
                            selection: req.selection,
                            target: req.target,
                            property: dest,
                        };
                        conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)
                            .unwrap();
                        conn.flush().unwrap();
                        return;
                    }
                    _ => {}
                }
            }
            let now = Instant::now();
            assert!(now < deadline, "reentrant X11 peer timed out (deadlock!)");
            let remaining = deadline.saturating_duration_since(now);
            let ts = Timespec {
                tv_sec: remaining.as_secs() as i64,
                tv_nsec: remaining.subsec_nanos() as i64,
            };
            let mut fds = [PollFd::new(conn.stream(), PollFlags::IN)];
            let _ = poll(&mut fds, Some(&ts));
        }
    });
    ready_rx.recv().unwrap();

    let clip = client_a.load(ClipboardSelection::Clipboard).unwrap();
    peer.join().unwrap();
    assert_eq!(
        clip,
        TextRead::Text(SelectionValue::ForeignBytes {
            bytes: b"got-primary:reentrant-primary\r\n".to_vec(),
            encoding: ForeignSelectionEncoding::Utf8,
        })
    );
}
