use super::super::{CODING_CAT_MAX, CodingCat, CodingDetectionBindings, SourceBlock, WalkStop};
use super::*;

fn scan(bytes: &[u8], block: SourceBlock) -> super::super::UndecidedScan {
    scan_with_null_policy(bytes, block, false)
}

fn scan_with_null_policy(
    bytes: &[u8],
    block: SourceBlock,
    inhibit_null: bool,
) -> super::super::UndecidedScan {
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
        inhibit_null,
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
fn file_gap_iso_escape_early_exit_does_not_mint_complete_utf8_evidence() {
    // ESC 1 is an ISO-2022 end-composition escape. It precedes the first
    // high byte, so the ASCII scan reaches its ISO detector early-exit arm.
    let bytes = b"\x1b1ascii \xc3\xa9\n";
    let text = std::str::from_utf8(bytes).expect("the whole source is canonical UTF-8");
    let escape = bytes.iter().position(|&byte| byte == 0x1b).unwrap();
    let first_high = bytes.iter().position(|&byte| !byte.is_ascii()).unwrap();
    assert!(escape < first_high);
    let mut iso = super::super::DetectInfo::default();
    assert!(super::super::detect_iso_2022(bytes, 0, false, &mut iso));
    assert_ne!(iso.found & super::super::MASK_ISO, 0);

    for block in [SourceBlock::More, SourceBlock::Last] {
        let scanned = scan(bytes, block);
        assert_eq!(
            scanned.di.checked & super::super::MASK_ISO,
            super::super::MASK_ISO
        );
        // UTF-8 itself completed; the unavailable evidence specifically
        // comes from the incomplete ordinary ASCII/EOL scan, not bad UTF-8.
        assert!(matches!(
            scanned.di.utf8_extent,
            super::super::CanonicalUtf8Extent::Complete { chars }
                if chars == text.chars().count()
        ));
        assert_eq!(scanned.file_utf8, FileUtf8Evidence::Unavailable);
        assert!(matches!(
            scan("1ascii é\n".as_bytes(), block).file_utf8,
            FileUtf8Evidence::Complete { .. }
        ));
    }
}

#[test]
fn file_gap_null_byte_policy_controls_complete_utf8_evidence() {
    crate::test_utils::init_test_tracing();
    let manager = super::super::CodingSystemManager::new();
    let bytes = b"a\0\xc3\xa9\n";
    let text = std::str::from_utf8(bytes).expect("NUL is valid canonical UTF-8");
    let expected = FileUtf8Evidence::Complete {
        chars: text.chars().count(),
        eol: FileUtf8Eol::Lf,
    };
    for block in [SourceBlock::More, SourceBlock::Last] {
        let ordinary = scan_with_null_policy(bytes, block, false);
        assert!(ordinary.null_byte_found);
        assert_eq!(
            ordinary.di.rejected & super::super::MASK_UTF_8,
            super::super::MASK_UTF_8
        );
        assert_eq!(ordinary.file_utf8, FileUtf8Evidence::Unavailable);

        let inhibited = scan_with_null_policy(bytes, block, true);
        assert!(!inhibited.null_byte_found);
        assert_ne!(
            inhibited.di.found & super::super::cat_mask(CodingCat::Utf8Nosig),
            0
        );
        assert_eq!(inhibited.file_utf8, expected);

        // Exercise the registered undecided policy as well as the scanner:
        // GLOBAL supplies inhibit-null-byte-detection's actual input value.
        for global in [false, true] {
            let selected = select_for_file_gap(
                &manager,
                RuntimeCodingSystem::from_symbol(intern("prefer-utf-8")),
                bytes,
                block,
                neovm_value::tagged::SymbolMode::Bare,
                global,
            );
            if global {
                assert!(matches!(
                    selected.selection(),
                    Some(CodingReadSelection::Rebase(coding))
                        if coding.symbol() == intern("utf-8")
                ));
            }
            let (source, evidence) = selected.into_input().into_parts();
            assert!(std::ptr::eq(source, bytes.as_slice()));
            assert_eq!(
                evidence,
                if global {
                    expected
                } else {
                    FileUtf8Evidence::Unavailable
                }
            );
        }
    }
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
fn file_gap_generated_large_payload_carries_late_unicode_count_without_another_scan() {
    let ascii_line = b"(generated-ascii-line 0123456789 abcdefghijklmnopqrstuvwxyz)\n";
    let prefix_lines = 78_000 / ascii_line.len();
    let suffix_lines = (250_000 - prefix_lines * ascii_line.len()) / ascii_line.len();
    let unicode = "éλø界語漢字";
    let unicode_chars = unicode.chars().count();
    let ascii_bytes = (prefix_lines + suffix_lines) * ascii_line.len();
    let mut bytes = ascii_line.repeat(prefix_lines);
    let first_high_byte = bytes.len();
    bytes.extend_from_slice(unicode.as_bytes());
    bytes.extend_from_slice(&ascii_line.repeat(suffix_lines));
    assert!((77_000..79_000).contains(&first_high_byte));
    assert!((249_000..251_000).contains(&bytes.len()));
    assert_eq!(unicode.len(), 18);
    assert_eq!(unicode_chars, 7);
    assert_eq!(
        bytes.iter().filter(|byte| !byte.is_ascii()).count(),
        unicode.len()
    );
    assert_eq!(bytes.len(), ascii_bytes + unicode.len());
    assert_eq!(
        scan(&bytes, SourceBlock::More).file_utf8,
        FileUtf8Evidence::Complete {
            chars: ascii_bytes + unicode_chars,
            eol: FileUtf8Eol::Lf
        }
    );
}
