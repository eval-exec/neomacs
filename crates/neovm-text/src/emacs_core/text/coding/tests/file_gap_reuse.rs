use super::super::{CODING_CAT_MAX, CodingCat, CodingDetectionBindings, SourceBlock, WalkStop};
use super::*;

fn scan(bytes: &[u8], block: SourceBlock) -> super::super::UndecidedScan {
    let mut systems = [None; CODING_CAT_MAX];
    systems[CodingCat::Utf8Nosig as usize] = Some(intern("utf-8"));
    let bindings = CodingDetectionBindings {
        priorities: vec![CodingCat::Utf8Nosig as usize],
        systems,
        charset: None,
    };
    super::super::scan_undecided::<true>(
        &bindings,
        bytes,
        bytes.len(),
        false,
        block,
        WalkStop::AtFirstFoundPreferUtf8,
        false,
    )
}

#[test]
fn file_gap_utf8_more_complete_extent_carries_count_and_lf_state() {
    for block in [SourceBlock::More, SourceBlock::Last] {
        assert_eq!(
            scan("abcé\n".as_bytes(), block).file_utf8,
            FileUtf8Evidence::Complete {
                chars: 5,
                eol: FileUtf8Eol::Lf
            }
        );
        assert_eq!(
            scan("λé".as_bytes(), block).file_utf8,
            FileUtf8Evidence::Complete {
                chars: 2,
                eol: FileUtf8Eol::None
            }
        );
        assert_eq!(
            scan("é\r\n".as_bytes(), block).file_utf8,
            FileUtf8Evidence::Complete {
                chars: 3,
                eol: FileUtf8Eol::CarriageReturn
            }
        );
    }
    for scalar in [
        '\u{80}',
        '\u{7ff}',
        '\u{800}',
        '\u{d7ff}',
        '\u{e000}',
        '\u{10000}',
        '\u{10ffff}',
    ] {
        let text = scalar.to_string();
        assert_eq!(
            scan(text.as_bytes(), SourceBlock::More).file_utf8,
            FileUtf8Evidence::Complete {
                chars: 1,
                eol: FileUtf8Eol::None
            }
        );
    }
}

#[test]
fn file_gap_utf8_more_partial_tail_never_mints_complete_evidence() {
    for bytes in [b"caf\xc3".as_slice(), b"caf\xe2\x82", b"caf\xf0\x90\x80"] {
        assert_eq!(
            scan(bytes, SourceBlock::More).file_utf8,
            FileUtf8Evidence::Partial
        );
        assert!(!matches!(
            scan(bytes, SourceBlock::Last).file_utf8,
            FileUtf8Evidence::Complete { .. }
        ));
    }
}

#[test]
fn file_gap_utf8_raw_extended_overlong_surrogate_and_bom_do_not_mint_proof() {
    for bytes in [
        b"a\xc0\x80".as_slice(),
        b"a\xc1\xbf",
        b"a\xe0\x80\x80",
        b"a\xed\xa0\x80",
        b"a\xf0\x80\x80\x80",
        b"a\xf4\x90\x80\x80",
        b"a\xf5\x80\x80\x80",
        b"a\xf8\x88\x80\x80\x80",
        b"a\xfc\x84\x80\x80\x80\x80",
        b"a\xff",
        b"\xef\xbb\xbf",
        b"\xef\xbb\xbfx",
        b"a\x80",
    ] {
        assert!(
            !matches!(
                scan(bytes, SourceBlock::More).file_utf8,
                FileUtf8Evidence::Complete { .. }
            ),
            "{bytes:?}"
        );
    }
    // A BOM character away from the byte-order-mark position is ordinary
    // Unicode text, and needs neither signature removal nor re-encoding.
    assert_eq!(
        scan("a\u{feff}".as_bytes(), SourceBlock::More).file_utf8,
        FileUtf8Evidence::Complete {
            chars: 2,
            eol: FileUtf8Eol::None
        }
    );
    // The bounded optimization does not extend the all-ASCII undecided path.
    assert_eq!(
        scan(b"ascii\n", SourceBlock::More).file_utf8,
        FileUtf8Evidence::Unavailable
    );
}

#[test]
fn file_gap_evidence_collection_preserves_existing_detection_verdicts() {
    let mut systems = [None; CODING_CAT_MAX];
    systems[CodingCat::Utf8Nosig as usize] = Some(intern("utf-8"));
    let bindings = CodingDetectionBindings {
        priorities: vec![CodingCat::Utf8Nosig as usize],
        systems,
        charset: None,
    };
    for bytes in [
        b"plain\n".as_slice(),
        b"caf\xc3\xa9\n",
        b"caf\xc3",
        b"\0x\xc3\xa9",
        b"a\xc0\x80",
        b"a\xed\xa0\x80",
        b"\xef\xbb\xbf",
        b"x\xff\n",
    ] {
        for block in [SourceBlock::More, SourceBlock::Last] {
            let ordinary = super::super::scan_undecided::<false>(
                &bindings,
                bytes,
                bytes.len(),
                false,
                block,
                WalkStop::AtFirstFoundPreferUtf8,
                false,
            );
            let carried = super::super::scan_undecided::<true>(
                &bindings,
                bytes,
                bytes.len(),
                false,
                block,
                WalkStop::AtFirstFoundPreferUtf8,
                false,
            );
            assert_eq!(
                (
                    ordinary.di.checked,
                    ordinary.di.found,
                    ordinary.di.rejected,
                    ordinary.null_byte_found,
                    ordinary.found_at
                ),
                (
                    carried.di.checked,
                    carried.di.found,
                    carried.di.rejected,
                    carried.null_byte_found,
                    carried.found_at
                ),
                "{bytes:?} {block:?}"
            );
        }
    }
}

#[test]
fn file_gap_read_selection_binds_evidence_to_original_source() {
    crate::test_utils::init_test_tracing();
    let manager = super::super::CodingSystemManager::new();
    let bytes = "source é\n".as_bytes();
    let selected = select_for_file_gap(
        &manager,
        RuntimeCodingSystem::from_symbol(intern("prefer-utf-8")),
        bytes,
        SourceBlock::More,
        neovm_value::tagged::SymbolMode::Bare,
        false,
    );
    assert!(matches!(
        selected.selection(),
        Some(CodingReadSelection::Rebase(_))
    ));
    let input = selected.into_input();
    assert!(std::ptr::eq(input.bytes(), bytes));
    let (source, evidence) = input.into_parts();
    assert!(std::ptr::eq(source, bytes));
    assert_eq!(
        evidence,
        FileUtf8Evidence::Complete {
            chars: 9,
            eol: FileUtf8Eol::Lf
        }
    );
}

#[test]
fn file_gap_real_bytecomp_payload_carries_late_unicode_count_without_another_scan() {
    let bytes = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../lisp/emacs-lisp/bytecomp.el"
    ));
    assert_eq!(bytes.len(), 258413);
    assert_eq!(
        scan(bytes, SourceBlock::More).file_utf8,
        FileUtf8Evidence::Complete {
            chars: 258402,
            eol: FileUtf8Eol::Lf
        }
    );
}
