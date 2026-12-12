//! The Wayland foreign-selection pipe reader's transfer state machine.
//!
//! Protocol objects and ownership live in Winit (its own unit tests cover
//! them); this reader owns one pipe per read, so these tests drive
//! `pump_read` and the wake pipe directly without a compositor.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::time::Instant;

use neomacs_display_protocol::{ForeignSelectionEncoding, SelectionValue};

use super::{
    MAX_SELECTION_BYTES, TRANSFER_IDLE_TIMEOUT, drain_wake_pipe, pump_read, set_non_blocking,
};
use super::{PumpOutcome, PumpStep, ReadTransfer};
use crate::clipboard::text_policy::TextMime;

fn read_transfer(reader: std::io::PipeReader, mime: TextMime, now: Instant) -> ReadTransfer {
    ReadTransfer {
        reader,
        mime,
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
        let mut transfer = read_transfer(reader, mime, now);
        let bytes = complete(pump_read(&mut transfer, now));
        assert_eq!(bytes, b"one\r\ntwo\r\n");
        assert_eq!(transfer.mime, mime);
    }
}

#[test]
fn empty_transfer_completes_as_empty_foreign_value() {
    let (reader, writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("non-blocking reader");
    drop(writer);

    let now = Instant::now();
    let mut transfer = read_transfer(reader, TextMime::Utf8String, now);
    let bytes = complete(pump_read(&mut transfer, now));
    assert!(bytes.is_empty());
    assert_eq!(
        transfer.mime.into_foreign_value(bytes),
        SelectionValue::ForeignBytes {
            bytes: Vec::new(),
            encoding: ForeignSelectionEncoding::Utf8,
        }
    );
}

#[test]
fn stalled_read_transfer_times_out_at_idle_deadline() {
    let (reader, _writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("non-blocking reader");

    let now = Instant::now();
    let mut transfer = read_transfer(reader, TextMime::TextPlainUtf8, now);
    assert!(matches!(pump_read(&mut transfer, now), PumpStep::Pending));

    let late = now + TRANSFER_IDLE_TIMEOUT + std::time::Duration::from_millis(1);
    timed_out(pump_read(&mut transfer, late));
}

#[test]
fn progressing_read_resets_idle_deadline_until_hard_deadline() {
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    set_non_blocking(reader.as_fd()).expect("non-blocking reader");

    let now = Instant::now();
    let mut transfer = read_transfer(reader, TextMime::TextPlainUtf8, now);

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
    let mut transfer = read_transfer(reader, TextMime::TextPlainUtf8, now);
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
