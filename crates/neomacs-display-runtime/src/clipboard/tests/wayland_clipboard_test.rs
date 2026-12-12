//! Unit tests for the native Wayland clipboard transfer and focus state.

use super::*;
use std::os::fd::OwnedFd;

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

// Two live client proxies with different text MIME types. Keep the peer
// socket open so it can hold a file descriptor sent by the client.
fn clipboard_offers() -> (
    SeatEntry,
    Connection,
    wl_data_offer::WlDataOffer,
    wl_registry::WlRegistry,
    EventQueue<WorkerState>,
    std::os::unix::net::UnixStream,
) {
    let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    let connection = Connection::from_socket(client).unwrap();
    let queue = connection.new_event_queue::<WorkerState>();
    let qh = queue.handle();
    let registry = connection.display().get_registry(&qh, ());
    let mut seat = SeatEntry::new(1, registry.bind(1, 1, &qh, ()));
    let mimes = OfferMimes::default();
    mimes.push("text/plain".into());
    let secondary = registry.bind::<wl_data_offer::WlDataOffer, _, _>(2, 1, &qh, mimes);
    seat.selection_offer = Some(secondary);
    let focused =
        registry.bind::<wl_data_offer::WlDataOffer, _, _>(3, 1, &qh, OfferMimes::default());
    (seat, connection, focused, registry, queue, server)
}

fn focused_snapshot(
    connection: &Connection,
    offer: &wl_data_offer::WlDataOffer,
    seat: &SeatEntry,
) -> ClipboardOffer {
    ClipboardOffer::from_live_offer(
        connection.clone(),
        offer.clone(),
        vec!["text/plain;charset=utf-8".into()],
        seat.seat.id(),
    )
}

#[test]
fn focused_clipboard_offer_takes_precedence_over_the_secondary_device() {
    let (seat, connection, raw, _registry, _queue, _server) = clipboard_offers();
    let secondary = seat.selection_offer.as_ref().unwrap().clone();

    let ClipboardRead::Focused(chosen) = seat
        .clipboard_offer(Some(focused_snapshot(&connection, &raw, &seat)))
        .unwrap()
    else {
        panic!("a live snapshot for this seat is the focused offer");
    };
    assert_eq!(chosen.offer_id(), raw.id());
    assert_eq!(
        TextMime::choose(chosen.mime_types()),
        Some(TextMime::TextPlainUtf8)
    );

    // A new selection can retire the snapshot while the request is queued.
    raw.destroy();
    for stale_or_missing in [Some(focused_snapshot(&connection, &raw, &seat)), None] {
        let ClipboardRead::Secondary(offer, types) =
            seat.clipboard_offer(stale_or_missing).unwrap()
        else {
            panic!("a retired or missing snapshot uses the secondary device");
        };
        assert_eq!(offer.id(), secondary.id());
        assert_eq!(TextMime::choose(&types), Some(TextMime::TextPlain));
    }
}

#[test]
fn focused_offer_for_another_seat_uses_the_secondary_device() {
    let (seat, connection, raw, registry, queue, _server) = clipboard_offers();
    let qh = queue.handle();
    let other = registry.bind::<wl_seat::WlSeat, _, _>(4, 1, &qh, ());
    let foreign = ClipboardOffer::from_live_offer(
        connection,
        raw,
        vec!["text/plain;charset=utf-8".into()],
        other.id(),
    );
    assert!(foreign.is_alive());

    let ClipboardRead::Secondary(offer, types) = seat.clipboard_offer(Some(foreign)).unwrap()
    else {
        panic!("a snapshot for another seat is not this worker's focused offer");
    };
    assert_eq!(offer.id(), seat.selection_offer.unwrap().id());
    assert_eq!(TextMime::choose(&types), Some(TextMime::TextPlain));
}

#[test]
fn focused_offer_retired_after_selection_retries_the_secondary_receive() {
    let (seat, connection, raw, _registry, _queue, _server) = clipboard_offers();
    let snapshot = focused_snapshot(&connection, &raw, &seat);
    let ClipboardRead::Focused(chosen) = seat
        .clipboard_offer(Some(focused_snapshot(&connection, &raw, &seat)))
        .unwrap()
    else {
        panic!("the snapshot is alive when it is chosen");
    };
    assert_eq!(chosen.offer_id(), raw.id());
    assert_eq!(
        TextMime::choose(chosen.mime_types()),
        Some(TextMime::TextPlainUtf8)
    );
    raw.destroy();

    let error = snapshot
        .receive(
            "text/plain;charset=utf-8",
            ClipboardReceiveBound {
                max_bytes: 64,
                idle: Duration::from_millis(200),
                total: Duration::from_millis(500),
            },
        )
        .expect_err("a destroyed offer is retired, not an empty selection");
    assert!(matches!(error, ClipboardReceiveError::Retired), "{error}");

    let ClipboardRead::Secondary(offer, types) = seat.clipboard_offer(None).unwrap() else {
        panic!("the fallback is the secondary device");
    };
    assert_ne!(offer.id(), snapshot.offer_id());
    let mime = TextMime::choose(&types).unwrap();
    assert_eq!(mime, TextMime::TextPlain);

    let (mut reader, writer) = std::io::pipe().unwrap();
    let received = seat
        .receive_secondary(&offer, mime, writer.as_fd())
        .unwrap();
    drop(writer);
    assert_eq!(received, TextMime::TextPlain);

    // Only a successful receive on the remaining proxy can send a copy of
    // the writer to the peer. A silently dropped request would give EOF.
    connection.flush().unwrap();
    set_non_blocking(reader.as_fd()).unwrap();
    assert_eq!(
        reader.read(&mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn retired_clipboard_offers_do_not_synthesize_empty_text() {
    let (mut seat, connection, raw, _registry, _queue, _server) = clipboard_offers();
    let snapshot = focused_snapshot(&connection, &raw, &seat);
    raw.destroy();
    let secondary = seat.selection_offer.as_ref().unwrap().clone();
    assert!(secondary.is_alive());
    secondary.destroy();

    // The dead snapshot is not the focused path. The secondary proxy is the
    // one read, and a dead id is an absence, not empty text.
    let ClipboardRead::Secondary(offer, types) = seat.clipboard_offer(Some(snapshot)).unwrap()
    else {
        panic!("a dead snapshot falls back to the secondary offer");
    };
    let mime = TextMime::choose(&types).unwrap();
    let (_reader, writer) = std::io::pipe().unwrap();
    assert_eq!(
        seat.receive_secondary(&offer, mime, writer.as_fd()),
        Err(TextRead::NotObservable)
    );
    seat.selection_offer = None;
    assert_eq!(
        seat.receive_secondary(&offer, mime, writer.as_fd()),
        Err(TextRead::NoSelection)
    );
}
