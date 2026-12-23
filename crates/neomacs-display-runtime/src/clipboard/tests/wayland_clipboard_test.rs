//! The Wayland foreign-selection pipe reader's transfer state machine.
//!
//! Protocol objects and ownership live in Winit (its own unit tests cover
//! them); this reader owns one pipe per read, so these tests drive
//! `pump_read` and the wake pipe directly without a compositor.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::time::Instant;

use neomacs_display_protocol::{
    ForeignSelectionEncoding, SelectionBytes, SelectionData, SelectionTarget, SelectionValue,
};

use super::{
    MAX_SELECTION_BYTES, TRANSFER_IDLE_TIMEOUT, choose_mime_for_target, drain_wake_pipe,
    offer_target_list, pump_read, set_non_blocking,
};
use super::{MimeChoice, PumpOutcome, PumpStep, ReadTransfer};
use crate::clipboard::text_policy::TextMime;

fn read_transfer(
    reader: std::io::PipeReader,
    mime: String,
    encoding: ForeignSelectionEncoding,
    now: Instant,
) -> ReadTransfer {
    ReadTransfer {
        reader,
        mime,
        encoding,
        bytes: Vec::new(),
        idle_deadline: now + TRANSFER_IDLE_TIMEOUT,
        hard_deadline: now + super::MAX_TRANSFER_DURATION,
        reply: None,
    }
}

fn complete(outcome: PumpStep) -> Vec<u8> {
    match outcome {
        PumpStep::Done(PumpOutcome::Complete(bytes)) => bytes,
        PumpStep::Done(PumpOutcome::Error(err)) => panic!("expected completion, got error: {err}"),
        PumpStep::Pending => panic!("expected completion, still pending"),
    }
}

fn timed_out(outcome: PumpStep) -> String {
    match outcome {
        PumpStep::Done(PumpOutcome::Error(err)) => {
            assert!(err.contains("timed out"), "unexpected error: {err}");
            err
        }
        PumpStep::Done(PumpOutcome::Complete(_)) => panic!("expected timeout, got completion"),
        PumpStep::Pending => panic!("expected timeout, still pending"),
    }
}

#[test]
fn pipe_transfer_preserves_raw_bytes_across_all_text_mimes() {
    for mime in TextMime::ALL {
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        set_non_blocking(reader.as_fd()).expect("non-blocking reader");
        writer.write_all(b"one\r\ntwo\r\n").expect("write");
        drop(writer);

        let now = Instant::now();
        let mut transfer = read_transfer(reader, mime.as_str().to_owned(), mime.encoding(), now);
        let bytes = complete(pump_read(&mut transfer, now));
        assert_eq!(bytes, b"one\r\ntwo\r\n");
        assert_eq!(transfer.mime, mime.as_str());
    }
}

#[test]
fn empty_transfer_completes_as_empty_foreign_value() {
    let (reader, writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("non-blocking reader");
    drop(writer);

    let now = Instant::now();
    let mut transfer = read_transfer(
        reader,
        TextMime::Utf8String.as_str().to_owned(),
        ForeignSelectionEncoding::Utf8,
        now,
    );
    let bytes = complete(pump_read(&mut transfer, now));
    assert!(bytes.is_empty());
    assert_eq!(
        SelectionValue::Foreign {
            data: SelectionData::Bytes(SelectionBytes::from_vec(bytes)),
            encoding: transfer.encoding,
        },
        SelectionValue::Foreign {
            data: SelectionData::Bytes(SelectionBytes::from_vec(Vec::new())),
            encoding: ForeignSelectionEncoding::Utf8,
        }
    );
}

#[test]
fn stalled_read_transfer_times_out_at_idle_deadline() {
    let (reader, _writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("non-blocking reader");

    let now = Instant::now();
    let mut transfer = read_transfer(
        reader,
        "text/plain;charset=utf-8".to_owned(),
        ForeignSelectionEncoding::String,
        now,
    );
    assert!(matches!(pump_read(&mut transfer, now), PumpStep::Pending));

    let late = now + TRANSFER_IDLE_TIMEOUT + std::time::Duration::from_millis(1);
    timed_out(pump_read(&mut transfer, late));
}

#[test]
fn progressing_read_resets_idle_deadline_until_hard_deadline() {
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("non-blocking reader");

    let now = Instant::now();
    let mut transfer = read_transfer(
        reader,
        "text/plain;charset=utf-8".to_owned(),
        ForeignSelectionEncoding::String,
        now,
    );

    writer.write_all(b"a").expect("write");
    assert!(matches!(pump_read(&mut transfer, now), PumpStep::Pending));

    // A second chunk just before the idle deadline keeps the transfer alive
    // and refreshes the idle deadline past the current hard deadline.
    let before_idle = now + TRANSFER_IDLE_TIMEOUT - std::time::Duration::from_millis(1);
    writer.write_all(b"b").expect("write");
    assert!(matches!(
        pump_read(&mut transfer, before_idle),
        PumpStep::Pending
    ));
    assert_eq!(transfer.bytes, b"ab");

    // The refreshed idle deadline does not extend the hard cap.
    let past_hard = now + super::MAX_TRANSFER_DURATION + std::time::Duration::from_millis(1);
    timed_out(pump_read(&mut transfer, past_hard));
}

#[test]
fn oversized_read_transfer_fails_cleanly_at_size_limit() {
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("non-blocking reader");
    writer.write_all(b"ab").expect("write");

    let now = Instant::now();
    let mut transfer = read_transfer(
        reader,
        "text/plain;charset=utf-8".to_owned(),
        ForeignSelectionEncoding::String,
        now,
    );
    transfer.bytes = vec![0; MAX_SELECTION_BYTES - 1];
    match pump_read(&mut transfer, now) {
        PumpStep::Done(PumpOutcome::Error(err)) => {
            assert!(err.contains("size limit"), "unexpected error: {err}");
        }
        _ => panic!("expected the size limit to stop the transfer"),
    }
}

#[test]
fn wake_pipe_drain_consumes_queued_bytes() {
    let (mut reader, mut writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("non-blocking reader");
    writer.write_all(&[1, 1, 1]).expect("write");

    drain_wake_pipe(&mut reader);
    let mut byte = [0_u8; 1];
    match reader.read(&mut byte) {
        Err(err) if err.kind() == ErrorKind::WouldBlock => {}
        other => panic!("wake pipe should be drained, got {other:?}"),
    }
    assert_ne!(reader.as_raw_fd(), -1);
}

#[test]
fn offered_mimes_become_an_ordered_symbol_target_vector() {
    let mimes = vec![
        "image/png".to_owned(),
        "application/x-neomacs-selection-owner-0000000000000001-1".to_owned(),
        "text/html".to_owned(),
        "text/plain;charset=utf-8".to_owned(),
        "image/png".to_owned(),
    ];
    let targets = offer_target_list(&mimes);
    let names: Vec<&str> = targets.as_slice().iter().map(|t| t.as_str()).collect();
    assert_eq!(
        names,
        vec!["image/png", "text/html", "text/plain;charset=utf-8"]
    );
    assert_eq!(
        choose_mime_for_target(
            &mimes,
            &SelectionTarget::new("application/x-neomacs-selection-owner-0000000000000001-1")
                .unwrap(),
        ),
        MimeChoice::Missing
    );
}

#[test]
fn arbitrary_mime_targets_require_the_exact_offered_spelling() {
    let offered = vec!["image/png".to_owned(), "text/html;charset=utf-8".to_owned()];

    let png = SelectionTarget::new("image/png").unwrap();
    assert_eq!(
        choose_mime_for_target(&offered, &png),
        MimeChoice::Exact {
            mime: "image/png".to_owned(),
            encoding: ForeignSelectionEncoding::String,
        }
    );

    // Case and parameters are exact; image/PNG or text/html are not the offer.
    let upper = SelectionTarget::new("image/PNG").unwrap();
    assert_eq!(
        choose_mime_for_target(&offered, &upper),
        MimeChoice::Missing
    );
    let html = SelectionTarget::new("text/html").unwrap();
    assert_eq!(choose_mime_for_target(&offered, &html), MimeChoice::Missing);

    // Arbitrary MIME data is tagged STRING (not text) like GNU's format-8 path.
    assert_eq!(
        ForeignSelectionEncoding::from_wire_type("image/png"),
        ForeignSelectionEncoding::String
    );
}

#[test]
fn exact_advertised_mime_wins_over_text_preference_and_unmatched_targets_fall_back() {
    let offered = vec![
        "image/png".to_owned(),
        "STRING".to_owned(),
        "text/plain".to_owned(),
        "UTF8_STRING".to_owned(),
    ];
    assert_eq!(
        choose_mime_for_target(&offered, &SelectionTarget::new("UTF8_STRING").unwrap()),
        MimeChoice::Exact {
            mime: "UTF8_STRING".to_owned(),
            encoding: ForeignSelectionEncoding::Utf8,
        }
    );
    assert_eq!(
        choose_mime_for_target(&offered, &SelectionTarget::new("STRING").unwrap()),
        MimeChoice::Exact {
            mime: "STRING".to_owned(),
            encoding: ForeignSelectionEncoding::String,
        }
    );
    // TEXT is not advertised verbatim, so the text-MIME preference applies.
    assert_eq!(
        choose_mime_for_target(&offered, &SelectionTarget::new("TEXT").unwrap()),
        MimeChoice::Text(TextMime::Utf8String)
    );

    let split_text = vec![
        "text/plain;charset=utf-8".to_owned(),
        "text/plain".to_owned(),
    ];
    assert_eq!(
        choose_mime_for_target(&split_text, &SelectionTarget::new("text/plain").unwrap()),
        MimeChoice::Exact {
            mime: "text/plain".to_owned(),
            encoding: ForeignSelectionEncoding::String,
        }
    );

    let image_only = vec!["image/png".to_owned()];
    assert_eq!(
        choose_mime_for_target(&image_only, &SelectionTarget::new("STRING").unwrap()),
        MimeChoice::TextMissing
    );

    // COMPOUND_TEXT and C_STRING need their exact offered spelling; a UTF-8
    // offer must not be decoded with their decoders.
    let utf8_only = vec!["text/plain;charset=utf-8".to_owned()];
    assert_eq!(
        choose_mime_for_target(&utf8_only, &SelectionTarget::new("COMPOUND_TEXT").unwrap()),
        MimeChoice::Missing
    );
    assert_eq!(
        choose_mime_for_target(&utf8_only, &SelectionTarget::new("C_STRING").unwrap()),
        MimeChoice::Missing
    );
    let compound = vec![
        "text/plain;charset=utf-8".to_owned(),
        "COMPOUND_TEXT".to_owned(),
    ];
    assert_eq!(
        choose_mime_for_target(&compound, &SelectionTarget::new("COMPOUND_TEXT").unwrap()),
        MimeChoice::Exact {
            mime: "COMPOUND_TEXT".to_owned(),
            encoding: ForeignSelectionEncoding::CompoundText,
        }
    );
}
