//! The text policy's decision table, pinned.
//!
//! Every row here is behaviour the backends must agree on: MIME preference,
//! raw foreign-selection tagging (preserving CR/CRLF and arbitrary bytes for
//! Lisp `gui-get-selection` decoding, #951), the arboard absence classifier,
//! and the Wayland native-vs-data-control routing.

use super::*;
use neomacs_display_protocol::{ForeignSelectionEncoding, SelectionValue};
use std::cell::Cell;

fn offered(mimes: &[&str]) -> Vec<String> {
    mimes.iter().map(|mime| (*mime).to_owned()).collect()
}

fn no_offer() -> Result<TextRead, String> {
    Ok(TextRead::NoSelection)
}

fn no_text_mime() -> Result<TextRead, String> {
    Ok(TextRead::TargetUnavailable)
}

#[test]
fn utf8_types_win_in_offer_order_and_plain_text_is_a_fallback() {
    assert_eq!(
        TextMime::choose(&offered(&[
            "text/plain",
            "UTF8_STRING",
            "text/plain;charset=utf-8"
        ])),
        Some(TextMime::Utf8String)
    );
    assert_eq!(
        TextMime::choose(&offered(&["TEXT", "text/plain;charset=utf-8"])),
        Some(TextMime::TextPlainUtf8)
    );
    assert_eq!(
        TextMime::choose(&offered(&["image/png", "text/plain"])),
        Some(TextMime::TextPlain)
    );
}

#[test]
fn offers_without_a_text_type_have_no_text() {
    assert_eq!(TextMime::choose(&offered(&[])), None);
    assert_eq!(
        TextMime::choose(&offered(&[
            "image/png",
            "text/plain;charset=iso-8859-1",
            "STRING"
        ])),
        None
    );
}

#[test]
fn text_mimes_preserve_raw_foreign_bytes_for_lisp_decoding() {
    for bytes in [
        b"a\r\nb\rc\n".as_slice(),
        b"#include <stdlib.h>\r\n".as_slice(),
        b"A\rB\n\rC\r\n\r\nD".as_slice(),
        b"a\r\nb\r\n".as_slice(),
        b"a\rb".as_slice(),
        b"raw\xffbytes\r\n".as_slice(),
    ] {
        for mime in TextMime::ALL {
            let expected_encoding = match mime {
                TextMime::TextPlainUtf8 | TextMime::Utf8String => ForeignSelectionEncoding::Utf8,
                TextMime::TextPlain => ForeignSelectionEncoding::String,
            };
            assert_eq!(
                mime.into_foreign_value(bytes.to_vec()),
                SelectionValue::ForeignBytes {
                    bytes: bytes.to_vec(),
                    encoding: expected_encoding,
                }
            );
        }
    }
}

#[test]
fn arboard_content_not_available_is_an_indeterminate_absence() {
    // arboard reports empty and unreadable-format with one error, so the
    // policy must not claim to know which one it was.
    assert_eq!(
        classify_arboard(&arboard::Error::ContentNotAvailable),
        Some(TextAbsence::Indeterminate)
    );
    for err in [
        arboard::Error::ClipboardNotSupported,
        arboard::Error::ClipboardOccupied,
        arboard::Error::ConversionFailure,
    ] {
        assert_eq!(classify_arboard(&err), None, "{err:?} is a failure");
    }
}

#[test]
fn native_text_is_returned_without_consulting_data_control() {
    let consulted = Cell::new(false);
    let result = text_or_fallback(
        Ok(TextRead::Text(SelectionValue::decoded("native\r\n"))),
        || {
            consulted.set(true);
            Ok(Some(TextRead::Text(SelectionValue::foreign_utf8(
                b"data-control",
            ))))
        },
    );
    assert_eq!(
        result,
        Ok(TextRead::Text(SelectionValue::decoded("native\r\n")))
    );
    assert!(!consulted.get());
}

#[test]
fn missing_selection_offer_reads_through_data_control() {
    // Hyprland delivers the selection only to winit's data device, so our
    // secondary data device never holds an offer.
    let result = text_or_fallback(no_offer(), || {
        Ok(Some(TextRead::Text(SelectionValue::foreign_utf8(
            b"foreign",
        ))))
    });
    assert_eq!(
        result,
        Ok(TextRead::Text(SelectionValue::foreign_utf8(b"foreign")))
    );
}

#[test]
fn missing_text_mime_reads_through_data_control() {
    let result = text_or_fallback(no_text_mime(), || {
        Ok(Some(TextRead::Text(SelectionValue::foreign_utf8(
            b"text from data-control",
        ))))
    });
    assert_eq!(
        result,
        Ok(TextRead::Text(SelectionValue::foreign_utf8(
            b"text from data-control"
        )))
    );
}

#[test]
fn empty_transfer_is_text_not_a_missing_selection() {
    let result = text_or_fallback(Ok(TextRead::Text(SelectionValue::decoded(""))), || {
        panic!("an empty transfer must not consult data-control")
    });
    assert_eq!(result, Ok(TextRead::Text(SelectionValue::decoded(""))));
}

/// An unseen selection asks data-control, which needs no seat focus, and is
/// still an absence when data-control cannot answer (#889).
#[test]
fn an_unseen_selection_reads_through_data_control() {
    let read = text_or_fallback(Ok(TextRead::NotObservable), || {
        Ok(Some(TextRead::Text(SelectionValue::foreign_utf8(
            b"from data-control",
        ))))
    });
    assert_eq!(
        read,
        Ok(TextRead::Text(SelectionValue::foreign_utf8(
            b"from data-control"
        )))
    );
    let absent = text_or_fallback(Ok(TextRead::NotObservable), || Ok(None));
    assert_eq!(absent, Ok(TextRead::NotObservable));
}

/// A real transport failure is not masked by data-control and stays an error,
/// which `execute_command` logs at WARN.
#[test]
fn transport_failures_are_not_masked_by_data_control() {
    for message in [
        "Wayland clipboard transfer timed out",
        "Wayland clipboard worker stopped",
    ] {
        let result = text_or_fallback(Err(message.to_owned()), || {
            panic!("{message} must not consult data-control")
        });
        assert_eq!(result, Err(message.to_owned()));
    }
}

#[test]
fn a_failed_fallback_keeps_native_absence() {
    let result = text_or_fallback(no_offer(), || {
        Err("data-control transfer timed out".to_owned())
    });
    assert_eq!(result, Ok(TextRead::NoSelection));
}

#[test]
fn a_compositor_without_data_control_keeps_native_absence() {
    let result = text_or_fallback(no_text_mime(), || Ok(None));
    assert_eq!(result, Ok(TextRead::TargetUnavailable));
}

#[test]
fn a_clipboard_absence_may_be_answered_by_data_control() {
    let consulted = Cell::new(false);
    let result = wayland_read(ClipboardSelection::Clipboard, no_offer(), || {
        consulted.set(true);
        Ok(Some(TextRead::Text(SelectionValue::foreign_utf8(
            b"foreign",
        ))))
    });
    assert!(consulted.get(), "CLIPBOARD must consult the fallback");
    assert_eq!(
        result,
        Ok(TextRead::Text(SelectionValue::foreign_utf8(b"foreign")))
    );
}

#[test]
fn a_primary_absence_never_consults_data_control() {
    let result = wayland_read(ClipboardSelection::Primary, no_offer(), || {
        panic!("PRIMARY must not consult the data-control fallback")
    });
    assert_eq!(result, Ok(TextRead::NoSelection));
}

#[test]
fn primary_text_is_returned_without_consulting_data_control() {
    let result = wayland_read(
        ClipboardSelection::Primary,
        Ok(TextRead::Text(SelectionValue::decoded("selected"))),
        || panic!("PRIMARY text must not consult the data-control fallback"),
    );
    assert_eq!(
        result,
        Ok(TextRead::Text(SelectionValue::decoded("selected")))
    );
}

#[test]
fn only_text_reaches_the_evaluator_facing_wire() {
    assert_eq!(
        TextRead::Text(SelectionValue::decoded("x")).into_option(),
        Some(SelectionValue::decoded("x"))
    );
    assert_eq!(
        TextRead::Text(SelectionValue::decoded("")).into_option(),
        Some(SelectionValue::decoded(""))
    );
    assert_eq!(TextRead::NoSelection.into_option(), None);
    assert_eq!(TextRead::TargetUnavailable.into_option(), None);
    assert_eq!(TextRead::NotObservable.into_option(), None);
    assert_eq!(TextRead::Indeterminate.into_option(), None);
}

#[test]
fn text_mime_spellings_round_trip_exactly() {
    for (mime, spelling) in [
        (TextMime::TextPlainUtf8, "text/plain;charset=utf-8"),
        (TextMime::Utf8String, "UTF8_STRING"),
        (TextMime::TextPlain, "text/plain"),
    ] {
        assert_eq!(mime.as_str(), spelling);
        assert_eq!(spelling.parse::<TextMime>(), Ok(mime));
        assert_eq!(TextMime::choose(&offered(&[spelling])), Some(mime));
    }
}

#[test]
fn text_mime_recognition_does_not_accept_aliases_or_normalize_names() {
    for spelling in [
        "TextPlainUtf8",
        "Utf8String",
        "TextPlain",
        "utf8_string",
        "TEXT/PLAIN",
        "text/plain;charset=UTF-8",
        " text/plain",
        "text/plain ",
        "text/plain; charset=utf-8",
    ] {
        assert!(spelling.parse::<TextMime>().is_err(), "{spelling}");
        assert_eq!(TextMime::choose(&offered(&[spelling])), None, "{spelling}");
    }
}
