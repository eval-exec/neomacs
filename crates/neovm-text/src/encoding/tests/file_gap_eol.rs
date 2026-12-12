use super::*;
use crate::emacs_core::coding::read_detection::FileUtf8Eol;
use crate::emacs_core::coding::{DecodeEolResolution, EolConversion, EolType, ResolvedEol};

fn ascii_gap(bytes: &[u8], eol: ResolvedEol) -> AsciiFileGap<'_> {
    AsciiFileGap {
        bytes,
        eol: DecodeEolResolution::Specified(eol),
    }
}

#[test]
fn ascii_file_gap_fuses_eol_rewrite_with_the_copy() {
    // GNU `decode_eol` (`src/coding.c:6761-6849`) applied to pure ASCII:
    // Unix copies, Mac turns every CR into LF, DOS drops the CR of CRLF.
    assert_eq!(
        ascii_gap(b"a\r\nb\n", ResolvedEol::Unix).materialize(),
        b"a\r\nb\n"
    );
    assert_eq!(
        ascii_gap(b"a\rb\r", ResolvedEol::Mac).materialize(),
        b"a\nb\n"
    );
    assert_eq!(
        ascii_gap(b"a\r\nb\r\n", ResolvedEol::Dos).materialize(),
        b"a\nb\n"
    );
    // A lone CR is data, not a DOS terminator, and stays put.
    assert_eq!(
        ascii_gap(b"a\rb\r\n", ResolvedEol::Dos).materialize(),
        b"a\rb\n"
    );
    // An inhibited or unseen EOL resolves to Unix: no rewrite.
    assert_eq!(
        AsciiFileGap {
            bytes: b"a\r\nb",
            eol: DecodeEolResolution::Inhibited,
        }
        .materialize(),
        b"a\r\nb"
    );
}

#[test]
fn ascii_file_gap_multibyte_takes_the_produced_length_as_char_count() {
    // Pure ASCII is one character per produced byte, so the LispString is
    // built from the proof: no `chars_in_multibyte` walk of the payload.
    let before = neovm_value::emacs_char::position_conversion_walked_bytes_for_test();
    let gap = ascii_gap(b"a\r\nb\r\n", ResolvedEol::Dos);
    let mut run = CodingRun::complete_source().with_dst_multibyte(true);
    let DecodedCoreText::Owned(text) = gap.into_text(true, &mut run) else {
        panic!("the ASCII gap produces an owned text");
    };
    let after = neovm_value::emacs_char::position_conversion_walked_bytes_for_test();
    assert_eq!(
        after - before,
        0,
        "the ASCII proof must not walk the payload"
    );
    assert!(text.is_multibyte());
    assert_eq!(text.as_bytes(), b"a\nb\n");
    assert_eq!(text.schars(), 4);
}

#[test]
fn ascii_file_gap_unibyte_destination_records_produced_chars() {
    let gap = ascii_gap(b"a\r\nb\r\n", ResolvedEol::Dos);
    let mut run = CodingRun::complete_source().with_dst_multibyte(false);
    let DecodedCoreText::Owned(text) = gap.into_text(false, &mut run) else {
        panic!("the ASCII gap produces an owned text");
    };
    assert!(!text.is_multibyte());
    assert_eq!(text.as_bytes(), b"a\nb\n");
    assert_eq!(run.produced_chars(), Some(4));
}

#[test]
fn file_gap_carried_eol_requires_unchanged_bytes_and_preserves_unseen_identity() {
    assert!(matches!(
        file_gap_unchanged_eol(
            FileUtf8Eol::None,
            EolType::Undecided,
            EolConversion::Enabled
        ),
        Some(DecodeEolResolution::NotSeen)
    ));
    assert!(matches!(
        file_gap_unchanged_eol(FileUtf8Eol::Lf, EolType::Undecided, EolConversion::Enabled),
        Some(DecodeEolResolution::Adjusted(ResolvedEol::Unix))
    ));
    for evidence in [FileUtf8Eol::None, FileUtf8Eol::Lf] {
        assert!(matches!(
            file_gap_unchanged_eol(evidence, EolType::Unix, EolConversion::Enabled),
            Some(DecodeEolResolution::Specified(ResolvedEol::Unix))
        ));
    }
    for configured in [
        EolType::Undecided,
        EolType::Unix,
        EolType::Dos,
        EolType::Mac,
    ] {
        assert!(
            file_gap_unchanged_eol(
                FileUtf8Eol::CarriageReturn,
                configured,
                EolConversion::Enabled
            )
            .is_none()
        );
        for evidence in [
            FileUtf8Eol::None,
            FileUtf8Eol::Lf,
            FileUtf8Eol::CarriageReturn,
        ] {
            assert!(
                file_gap_unchanged_eol(evidence, configured, EolConversion::Inhibited).is_none()
            );
        }
    }
    for configured in [EolType::Dos, EolType::Mac] {
        for evidence in [FileUtf8Eol::None, FileUtf8Eol::Lf] {
            assert!(file_gap_unchanged_eol(evidence, configured, EolConversion::Enabled).is_none());
        }
    }
}
