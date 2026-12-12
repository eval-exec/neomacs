//! Unit tests for the native Wayland clipboard transfer and focus state.

use super::*;
use std::os::fd::OwnedFd;
use wayland_client::protocol::wl_data_offer;

// Production snapshots come from Winit's device, so the worker never receives
// `wl_data_offer` events. The fixtures still bind a live offer proxy to build
// a `ClipboardOffer`; its events have no meaning here.
impl Dispatch<wl_data_offer::WlDataOffer, OfferMimes> for WorkerState {
    fn event(
        _: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        _: wl_data_offer::Event,
        _: &OfferMimes,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn pipe_transfer(
    mime: TextMime,
    payload: &str,
) -> (
    ReadTransfer,
    Receiver<Result<TextRead, String>>,
    Option<WriteTransfer>,
) {
    let (reader, writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("nonblocking reader");
    let writer_file = File::from(OwnedFd::from(writer));
    set_non_blocking(writer_file.as_fd()).expect("nonblocking writer");
    let (reply, rx) = crossbeam_channel::bounded(1);
    let now = Instant::now();
    let read = ReadTransfer {
        reader,
        mime,
        bytes: Vec::new(),
        idle_deadline: now + TRANSFER_IDLE_TIMEOUT,
        hard_deadline: now + MAX_TRANSFER_DURATION,
        reply: Some(reply),
    };
    let write = if payload.is_empty() {
        drop(writer_file);
        None
    } else {
        Some(WriteTransfer {
            writer: writer_file,
            bytes: Arc::from(payload),
            written: 0,
            idle_deadline: now + TRANSFER_IDLE_TIMEOUT,
            hard_deadline: now + MAX_TRANSFER_DURATION,
        })
    };
    (read, rx, write)
}

#[test]
fn read_and_write_transfers_preserve_raw_bytes_across_all_text_mimes() {
    for mime in TextMime::ALL {
        for sample in [
            "#include <stdlib.h>\r\n",
            "A\rB\n\rC\r\n\r\nD",
            "a\r\nb\r\n",
            "a\rb",
        ] {
            let (mut read, rx, mut write) = pipe_transfer(mime, sample);
            let now = Instant::now();
            if let Some(w) = write.as_mut() {
                assert_eq!(pump_write(w, now), TransferStep::Finished);
            }
            drop(write);
            assert_eq!(pump_read(&mut read, now), TransferStep::Finished);
            let expected = match mime {
                TextMime::TextPlainUtf8 | TextMime::Utf8String => {
                    SelectionValue::foreign_utf8(sample.as_bytes())
                }
                TextMime::TextPlain => SelectionValue::foreign_string(sample.as_bytes()),
            };
            assert_eq!(rx.recv().unwrap(), Ok(TextRead::Text(expected)));
        }
    }
}

#[test]
fn multiplexed_large_transfer_yields_per_turn_and_never_deadlocks() {
    // 300 KiB exceeds both Linux's 64 KiB pipe buffer and MAX_PUMP_BYTES_PER_TURN,
    // proving multi-turn yielding and deadlock-free self-paste multiplexing.
    let unit = "line1\r\nline2\rline3\n";
    let payload: String = unit.repeat(16_000);
    assert!(payload.len() > MAX_PUMP_BYTES_PER_TURN);

    let (mut read, rx, mut write) = pipe_transfer(TextMime::TextPlainUtf8, &payload);
    let mut read_done = false;
    let mut turns = 0usize;
    for _ in 0..10_000 {
        turns += 1;
        let now = Instant::now();
        if let Some(w) = write.as_mut()
            && pump_write(w, now) == TransferStep::Finished
        {
            write = None;
        }
        if pump_read(&mut read, now) == TransferStep::Finished {
            read_done = true;
            break;
        }
    }
    assert!(read_done, "multiplexed >256 KiB transfer must complete");
    assert!(
        turns > 1,
        "large transfer must span multiple turns instead of monopolizing the loop"
    );
    assert!(write.is_none(), "writer must drain and close");
    assert_eq!(
        rx.recv().unwrap(),
        Ok(TextRead::Text(SelectionValue::foreign_utf8(
            payload.as_bytes()
        )))
    );
}

#[test]
fn empty_transfer_completes_as_empty_foreign_value() {
    let (mut read, rx, write) = pipe_transfer(TextMime::TextPlainUtf8, "");
    assert!(write.is_none());
    assert_eq!(pump_read(&mut read, Instant::now()), TransferStep::Finished);
    assert_eq!(
        rx.recv().unwrap(),
        Ok(TextRead::Text(SelectionValue::foreign_utf8(Vec::new())))
    );
}

#[test]
fn stalled_read_transfer_times_out_at_idle_deadline() {
    let (reader, _writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("nonblocking reader");
    let (reply, rx) = crossbeam_channel::bounded(1);
    let start = Instant::now();
    let idle = start + Duration::from_millis(25);
    let mut read = ReadTransfer {
        reader,
        mime: TextMime::TextPlainUtf8,
        bytes: Vec::new(),
        idle_deadline: idle,
        hard_deadline: start + Duration::from_secs(30),
        reply: Some(reply),
    };
    assert_eq!(
        pump_read(&mut read, idle - Duration::from_millis(1)),
        TransferStep::Pending
    );
    assert_eq!(pump_read(&mut read, idle), TransferStep::Finished);
    assert_eq!(
        rx.recv().unwrap(),
        Err("Wayland clipboard transfer timed out".to_owned())
    );
}

#[test]
fn progressing_read_resets_idle_deadline_until_hard_deadline() {
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("nonblocking reader");
    let (reply, rx) = crossbeam_channel::bounded(1);
    let start = Instant::now();
    let mut read = ReadTransfer {
        reader,
        mime: TextMime::TextPlainUtf8,
        bytes: Vec::new(),
        idle_deadline: start + Duration::from_secs(3),
        hard_deadline: start + Duration::from_secs(10),
        reply: Some(reply),
    };
    writer.write_all(b"chunk1").expect("write chunk1");
    let t1 = start + Duration::from_secs(2);
    assert_eq!(pump_read(&mut read, t1), TransferStep::Pending);
    assert_eq!(read.idle_deadline, t1 + TRANSFER_IDLE_TIMEOUT);

    // At t=4s (past original 3s idle deadline, but within reset 5s idle deadline)
    // the transfer stays pending.
    let t2 = start + Duration::from_secs(4);
    assert_eq!(pump_read(&mut read, t2), TransferStep::Pending);

    // At t=10s (hard deadline), even a continuously trickling transfer stops.
    writer.write_all(b"chunk2").expect("write chunk2");
    assert_eq!(
        pump_read(&mut read, start + Duration::from_secs(10)),
        TransferStep::Finished
    );
    assert_eq!(
        rx.recv().unwrap(),
        Err("Wayland clipboard transfer timed out".to_owned())
    );
}

#[test]
fn oversized_read_transfer_fails_cleanly_at_size_limit() {
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("nonblocking reader");
    let (reply, rx) = crossbeam_channel::bounded(1);
    let now = Instant::now();
    let mut read = ReadTransfer {
        reader,
        mime: TextMime::TextPlainUtf8,
        bytes: vec![b'a'; MAX_SELECTION_BYTES],
        idle_deadline: now + TRANSFER_IDLE_TIMEOUT,
        hard_deadline: now + MAX_TRANSFER_DURATION,
        reply: Some(reply),
    };
    writer.write_all(b"x").expect("write overflow byte");
    assert_eq!(pump_read(&mut read, now), TransferStep::Finished);
    assert_eq!(
        rx.recv().unwrap(),
        Err("Wayland clipboard transfer exceeded size limit".to_owned())
    );
}

#[test]
fn focus_tracker_records_serial_on_enter_input_and_clears_on_leave() {
    let mut focus = FocusTracker::default();
    assert!(!focus.has_focus);
    assert_eq!(focus.latest_serial, 0);

    focus.on_keyboard_enter(42);
    assert!(focus.has_focus);
    assert_eq!(focus.latest_serial, 42);

    focus.on_input_serial(99);
    assert!(focus.has_focus);
    assert_eq!(focus.latest_serial, 99);

    focus.on_keyboard_leave();
    assert!(!focus.has_focus);
    assert_eq!(focus.latest_serial, 0);
}

#[test]
fn live_source_list_marker_reconcile_handles_first_store_rejection_and_never_evicts_owner() {
    #[derive(Clone, Debug, Eq, PartialEq)]
    struct FakeSource {
        id: u32,
        marker: String,
    }
    let src = |id: u32| FakeSource {
        id,
        marker: format!("application/x-neomacs-selection-owner-test-{id}"),
    };
    let offer_with = |marker: &str| vec!["text/plain;charset=utf-8".to_owned(), marker.to_owned()];

    let mut list = LiveSourceList::<FakeSource>::default();
    let mut destroyed = Vec::new();

    // First store silently rejected while a foreign client owns the selection:
    // the compositor's live offer lacks S1's private marker MIME, so S1 is
    // pruned even at index 0 and never shadows the foreign selection.
    let s1 = src(1);
    let foreign_offer = vec!["text/plain;charset=utf-8".to_owned()];
    list.push(s1.clone(), |s| destroyed.push(s.id));
    list.reconcile_store_sync(
        |s| s.id == 1,
        Some(Some(&foreign_offer)),
        |s| Some(s.marker.as_str()),
        |s| destroyed.push(s.id),
    );
    assert!(list.is_empty());
    assert_eq!(destroyed, vec![1]);
    assert_eq!(
        list.find_by_marker(&foreign_offer, |s| Some(s.marker.as_str())),
        None
    );

    // S2 is accepted: the compositor's live offer advertises S2's marker MIME.
    destroyed.clear();
    let s2 = src(2);
    let s2_offer = offer_with(&s2.marker);
    list.push(s2.clone(), |s| destroyed.push(s.id));
    list.reconcile_store_sync(
        |s| s.id == 2,
        Some(Some(&s2_offer)),
        |s| Some(s.marker.as_str()),
        |s| destroyed.push(s.id),
    );
    assert_eq!(
        list.find_by_marker(&s2_offer, |s| Some(s.marker.as_str())),
        Some(&s2)
    );
    assert!(destroyed.is_empty());

    // S3 is silently rejected while S2 remains active: live offer still carries S2's marker.
    let s3 = src(3);
    list.push(s3.clone(), |s| destroyed.push(s.id));
    list.reconcile_store_sync(
        |s| s.id == 3,
        Some(Some(&s2_offer)),
        |s| Some(s.marker.as_str()),
        |s| destroyed.push(s.id),
    );
    assert_eq!(destroyed, vec![3]);
    assert_eq!(
        list.find_by_marker(&s2_offer, |s| Some(s.marker.as_str())),
        Some(&s2)
    );

    // Burst of pipelined unconfirmed stores past MAX_LIVE_SOURCES never evicts confirmed S2.
    for id in 4..=(MAX_LIVE_SOURCES as u32 + 5) {
        list.push(src(id), |s| destroyed.push(s.id));
    }
    assert!(
        !destroyed.contains(&2),
        "confirmed owner S2 must never be evicted"
    );
    for id in 4..=(MAX_LIVE_SOURCES as u32 + 5) {
        list.reconcile_store_sync(
            |s| s.id == id,
            Some(Some(&s2_offer)),
            |s| Some(s.marker.as_str()),
            |s| destroyed.push(s.id),
        );
    }
    assert_eq!(
        list.find_by_marker(&s2_offer, |s| Some(s.marker.as_str())),
        Some(&s2)
    );

    // Delayed Cancel ordering: S10 is accepted and advertised in the live offer
    // BEFORE S2's Cancelled arrives; S10 is confirmed and kept, not pruned.
    let s10 = src(10);
    let s10_offer = offer_with(&s10.marker);
    list.push(s10.clone(), |s| destroyed.push(s.id));
    list.reconcile_store_sync(
        |s| s.id == 10,
        Some(Some(&s10_offer)),
        |s| Some(s.marker.as_str()),
        |s| destroyed.push(s.id),
    );
    assert_eq!(
        list.find_by_marker(&s10_offer, |s| Some(s.marker.as_str())),
        Some(&s10)
    );
    assert!(list.on_cancelled(&s2));
    assert_eq!(
        list.find_by_marker(&s10_offer, |s| Some(s.marker.as_str())),
        Some(&s10)
    );

    // Foreign client replaces S10: even before S10's Cancelled arrives, the
    // foreign offer has no matching marker, and once Cancelled arrives the list empties.
    assert_eq!(
        list.find_by_marker(&foreign_offer, |s| Some(s.marker.as_str())),
        None
    );
    assert!(list.on_cancelled(&s10));
    assert!(list.is_empty());
}

// Two separately bound `wl_seat` proxies for the same registry global (Winit's
// and this worker's) plus a live `wl_data_offer` to snapshot. Keep the peer
// socket open so it can hold a file descriptor sent by the client.
struct OfferFixture {
    seat: SeatEntry,
    connection: Connection,
    offer: wl_data_offer::WlDataOffer,
    _winit_seat: wl_seat::WlSeat,
    _registry: wl_registry::WlRegistry,
    _queue: EventQueue<WorkerState>,
    _server: std::os::unix::net::UnixStream,
}

fn offer_fixture(global: u32) -> OfferFixture {
    let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    let connection = Connection::from_socket(client).unwrap();
    let queue = connection.new_event_queue::<WorkerState>();
    let qh = queue.handle();
    let registry = connection.display().get_registry(&qh, ());
    let worker_seat = registry.bind::<wl_seat::WlSeat, _, _>(global, 1, &qh, ());
    let winit_seat = registry.bind::<wl_seat::WlSeat, _, _>(global, 1, &qh, ());
    assert_ne!(
        worker_seat.id(),
        winit_seat.id(),
        "production binds separate wl_seat proxies on Winit and worker queues"
    );
    let seat = SeatEntry::new(SeatKey::from_global_name(global), worker_seat);
    let offer = registry.bind::<wl_data_offer::WlDataOffer, _, _>(3, 1, &qh, OfferMimes::default());
    OfferFixture {
        seat,
        connection,
        offer,
        _winit_seat: winit_seat,
        _registry: registry,
        _queue: queue,
        _server: server,
    }
}

fn focused_snapshot(
    connection: &Connection,
    offer: &wl_data_offer::WlDataOffer,
    seat_key: SeatKey,
) -> ClipboardOffer {
    ClipboardOffer::from_live_offer(
        connection.clone(),
        offer.clone(),
        vec!["text/plain;charset=utf-8".into()],
        seat_key,
    )
}

fn receive_absence(seat: &SeatEntry, focused: Option<ClipboardOffer>) -> TextRead {
    match seat.start_clipboard_receive(focused) {
        Ok(_) => panic!("expected an absence, not a started transfer"),
        Err(ClipboardStartFailure::Absence(absence)) => absence,
        Err(ClipboardStartFailure::Error(err)) => panic!("expected an absence, got: {err}"),
    }
}

#[test]
fn focused_clipboard_offer_matches_distinct_seat_proxy_for_same_global() {
    let fixture = offer_fixture(1);
    let snapshot = focused_snapshot(&fixture.connection, &fixture.offer, fixture.seat.seat_key);
    // A live snapshot for the same registry global is readable even though
    // Winit's `wl_seat` proxy id differs from the worker's.
    let (reader, mime) = fixture
        .seat
        .start_clipboard_receive(Some(snapshot))
        .expect("the focused offer starts a non-blocking transfer");
    assert_eq!(mime, TextMime::TextPlainUtf8);
    drop(reader);
}

#[test]
fn snapshot_for_another_seat_global_is_not_read() {
    let fixture = offer_fixture(1);
    let foreign = focused_snapshot(
        &fixture.connection,
        &fixture.offer,
        SeatKey::from_global_name(4),
    );
    assert!(foreign.is_alive());
    assert_eq!(
        receive_absence(&fixture.seat, Some(foreign)),
        TextRead::NotObservable
    );
}

#[test]
fn retired_snapshot_is_not_observable_not_empty() {
    let fixture = offer_fixture(1);
    let snapshot = focused_snapshot(&fixture.connection, &fixture.offer, fixture.seat.seat_key);
    fixture.offer.destroy();
    assert_eq!(
        receive_absence(&fixture.seat, Some(snapshot)),
        TextRead::NotObservable,
        "a retired offer is not an empty selection"
    );
}

#[test]
fn missing_snapshot_is_no_selection() {
    let fixture = offer_fixture(1);
    assert_eq!(receive_absence(&fixture.seat, None), TextRead::NoSelection);
}

#[test]
fn clipboard_store_is_rejected_by_the_worker() {
    let (client, _server) = std::os::unix::net::UnixStream::pair().unwrap();
    let connection = Connection::from_socket(client).unwrap();
    let queue = connection.new_event_queue::<WorkerState>();
    let mut state = WorkerState::new(connection.clone(), queue.handle());
    let (reply, rx) = crossbeam_channel::bounded(1);
    state.handle_store(ClipboardSelection::Clipboard, Some("x".to_owned()), reply);
    assert_eq!(
        rx.recv().unwrap(),
        Err("CLIPBOARD stores run on the display event loop".to_owned())
    );
}

#[test]
fn focused_read_does_not_block_queued_primary_store_or_shutdown() {
    let (client, _server) = std::os::unix::net::UnixStream::pair().unwrap();
    let connection = Connection::from_socket(client).unwrap();
    let (mut wake_rx, mut wake_tx) = std::io::pipe().unwrap();
    set_non_blocking(wake_rx.as_fd()).unwrap();
    set_non_blocking(wake_tx.as_fd()).unwrap();

    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (load_reply, load_rx) = crossbeam_channel::bounded(1);
    let (ready_tx, ready_rx) = crossbeam_channel::bounded(1);
    let (done_tx, done_rx) = crossbeam_channel::bounded(1);

    let worker = std::thread::spawn(move || {
        let mut queue = connection.new_event_queue::<WorkerState>();
        let qh = queue.handle();
        let mut state = WorkerState::new(connection.clone(), qh.clone());
        let registry = connection.display().get_registry(&qh, ());
        let worker_seat = registry.bind::<wl_seat::WlSeat, _, _>(2, 5, &qh, ());
        let _winit_seat = registry.bind::<wl_seat::WlSeat, _, _>(2, 5, &qh, ());
        let seat_id = worker_seat.id();
        let focused_offer =
            registry.bind::<wl_data_offer::WlDataOffer, _, _>(3, 1, &qh, OfferMimes::default());

        let mut seat = SeatEntry::new(SeatKey::from_global_name(2), worker_seat);
        seat.has_keyboard_capability = true;
        seat.focus.on_keyboard_enter(7);
        state.seats.insert(seat_id.clone(), seat);
        state.latest_seat = Some(seat_id);

        let snapshot = focused_snapshot(&connection, &focused_offer, SeatKey::from_global_name(2));
        state.start_load(ClipboardSelection::Clipboard, Some(snapshot), load_reply);
        assert_eq!(
            state.active_reads.len(),
            1,
            "focused read must be queued onto active_reads instead of blocking"
        );
        let _ = ready_tx.send(());

        run_worker_loop(&mut queue, &mut state, cmd_rx, &mut wake_rx);
        let _ = done_tx.send(());
    });

    ready_rx
        .recv_timeout(Duration::from_millis(500))
        .expect("start_load must return without waiting for the foreign clipboard owner");
    assert!(
        matches!(load_rx.try_recv(), Err(TryRecvError::Empty)),
        "stalled foreign focused read must still be pending in active_reads"
    );

    // PRIMARY is the store the worker still owns. Disowning it must run while
    // the CLIPBOARD read is pending, and shutdown must not wait for that read.
    let (store_reply, store_rx) = crossbeam_channel::bounded(1);
    cmd_tx
        .send(WorkerCommand::Store {
            selection: ClipboardSelection::Primary,
            text: None,
            reply: store_reply,
        })
        .unwrap();
    let _ = wake_tx.write(&WAKE_BYTE);

    cmd_tx.send(WorkerCommand::Exit).unwrap();
    let _ = wake_tx.write(&WAKE_BYTE);

    done_rx
        .recv_timeout(Duration::from_millis(500))
        .expect("worker shutdown must not wait on a pending focused read");
    worker.join().unwrap();

    // Receiving the shutdown error (rather than RecvError/Disconnected) on
    // `store_rx` proves `handle_store` ran and queued `PendingSync::Store`
    // before `Exit` tore down the worker, while `load_rx` was still in
    // `active_reads`; shutdown then fails both.
    assert_eq!(
        store_rx.recv().unwrap(),
        Err("Wayland clipboard worker stopped".to_owned())
    );
    assert_eq!(
        load_rx.recv().unwrap(),
        Err("Wayland clipboard worker stopped".to_owned())
    );
}

#[test]
fn start_clipboard_receive_surfaces_io_error_without_fallback() {
    let fixture = offer_fixture(1);
    let (focused_client, focused_server) = std::os::unix::net::UnixStream::pair().unwrap();
    let focused_conn = Connection::from_socket(focused_client).unwrap();
    let focused_queue = focused_conn.new_event_queue::<WorkerState>();
    let focused_qh = focused_queue.handle();
    let focused_registry = focused_conn.display().get_registry(&focused_qh, ());
    let focused_offer = focused_registry.bind::<wl_data_offer::WlDataOffer, _, _>(
        3,
        1,
        &focused_qh,
        OfferMimes::default(),
    );
    drop(focused_server);

    let snapshot = focused_snapshot(&focused_conn, &focused_offer, fixture.seat.seat_key);
    assert!(snapshot.is_alive());
    let err = fixture
        .seat
        .start_clipboard_receive(Some(snapshot))
        .expect_err("a connection flush error must surface");
    assert!(
        matches!(err, ClipboardStartFailure::Error(_)),
        "expected an I/O error rather than an absence"
    );
}
