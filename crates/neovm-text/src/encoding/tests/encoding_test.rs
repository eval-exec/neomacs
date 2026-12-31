use super::*;

use crate::emacs_core::coding::EolConversion;

use neovm_value::error::{FlowKind, FlowResultExt as _};

use neovm_value::value::{Value, get_string_text_properties_for_value};

fn define_test_latin_charset() {
    // mule-conf.el:118, installed only by tests requiring this Lisp charset.
    crate::emacs_core::charset::builtin_define_charset_internal(&charset_define_args(
        "latin-iso8859-1",
        &[32, 127],
        Value::fixnum(65),
        None,
        Some(129),
        160,
    ))
    .unwrap();
}

#[test]
fn raw_text_downgrade_preserves_selected_raw_text_alias_identity() {
    crate::test_utils::init_test_tracing();
    let mut manager = crate::emacs_core::coding::CodingSystemManager::new();
    for name in ["raw-text", "raw-text-unix", "raw-text-dos", "raw-text-mac"] {
        let coding = RuntimeCodingSystem::from_symbol(intern(name));
        assert_eq!(coding.raw_text_equivalent(&manager), coding);
    }
    assert_eq!(
        RuntimeCodingSystem::from_symbol(intern("utf-8-dos")).raw_text_equivalent(&manager),
        RuntimeCodingSystem::from_symbol(intern("raw-text-dos")),
    );
    manager.add_alias("cr-raw-downgrade-alias", "raw-text-dos");
    let selected = RuntimeCodingSystem::from_symbol(intern("cr-raw-downgrade-alias"));
    // GNU coding.c:5943-5944 returns the selected name when its attrs are raw-text.
    assert_eq!(
        selected.raw_text_equivalent(&manager),
        selected,
        "an already raw-text alias must retain its actual coding identity",
    );
}

#[test]
fn read_shortcut_preserves_raw_aliases_and_requires_undecided_detection() {
    crate::test_utils::init_test_tracing();
    let mut manager = crate::emacs_core::coding::CodingSystemManager::new();
    manager.add_alias("cr-read-shortcut-raw-alias", "raw-text-unix");
    for name in [
        "binary",
        "no-conversion",
        "raw-text-unix",
        "cr-read-shortcut-raw-alias",
    ] {
        let coding = RuntimeCodingSystem::from_symbol(intern(name));
        assert!(coding.read_converts_nothing(&manager), "{name}");
    }
    manager.add_alias("cr-read-shortcut-undecided-alias", "undecided-unix");
    for name in [
        "undecided-unix",
        "prefer-utf-8-unix",
        "cr-read-shortcut-undecided-alias",
    ] {
        let coding = RuntimeCodingSystem::from_symbol(intern(name));
        assert!(coding.requires_detection(&manager), "{name}");
        assert!(!coding.read_converts_nothing(&manager), "{name}");
    }
    for name in ["raw-text-dos", "raw-text-mac", "utf-8-unix"] {
        let coding = RuntimeCodingSystem::from_symbol(intern(name));
        assert!(!coding.read_converts_nothing(&manager), "{name}");
    }
}

#[test]
fn registered_codec_default_char_preserves_full_emacs_range() {
    crate::test_utils::init_test_tracing();
    let mut manager = crate::emacs_core::coding::CodingSystemManager::new();
    let coding = RuntimeCodingSystem::from_symbol(intern("utf-16le"));
    for invalid in [-1, 0x40_0000] {
        manager
            .get_mut("utf-16le")
            .expect("native UTF-16 attrs")
            .default_char = Some('?');
        assert!(
            crate::emacs_core::coding::builtin_coding_system_put(
                &mut manager,
                &[
                    Value::symbol("utf-16le"),
                    Value::symbol(":default-char"),
                    Value::fixnum(invalid)
                ],
                neovm_value::tagged::value::SymbolMode::Bare
            )
            .is_err()
        );
        assert_eq!(
            manager
                .registered_coding(coding)
                .unwrap()
                .attrs()
                .effective_default_char(),
            Some(u32::from(b'?')),
            "invalid input leaves the compiled default character intact",
        );
    }
    for valid in [0x11_0000, 0, 0x10_ffff, 0x3f_ffff] {
        crate::emacs_core::coding::builtin_coding_system_put(
            &mut manager,
            &[
                Value::symbol("utf-16le"),
                Value::symbol(":default-char"),
                Value::fixnum(valid),
            ],
            neovm_value::tagged::value::SymbolMode::Bare,
        )
        .expect("set the compiled default through the public mutation seam");
        assert_eq!(
            manager
                .registered_coding(coding)
                .unwrap()
                .attrs()
                .effective_default_char(),
            Some(valid as u32),
            "the codec's getter must retain every valid Emacs character, including non-Unicode values",
        );
    }
}

#[test]
fn ascii_width() {
    crate::test_utils::init_test_tracing();
    assert_eq!(char_width('a'), 1);
    assert_eq!(char_width(' '), 1);
    assert_eq!(char_width('Z'), 1);
}

#[test]
fn cjk_width() {
    crate::test_utils::init_test_tracing();
    assert_eq!(char_width('中'), 2);
    assert_eq!(char_width('日'), 2);
    assert_eq!(char_width('あ'), 2);
    assert_eq!(char_width('ア'), 2);
}

#[test]
fn gnu_default_emoji_symbol_widths() {
    crate::test_utils::init_test_tracing();
    assert_eq!(char_width('\u{2603}'), 1);
    assert_eq!(char_width('\u{2615}'), 2);
    assert_eq!(char_width('\u{263A}'), 1);
}

#[test]
fn control_char_width() {
    crate::test_utils::init_test_tracing();
    assert_eq!(char_width('\0'), 2);
    assert_eq!(char_width('\x01'), 2); // ^A
    assert_eq!(char_width('\n'), 0);
    assert_eq!(char_width('\x7f'), 2); // ^?
    assert_eq!(char_width('\u{0080}'), 4);
    assert_eq!(char_width('\u{009f}'), 4);
}

#[test]
fn string_width_mixed() {
    crate::test_utils::init_test_tracing();
    assert_eq!(string_width("hello"), 5);
    assert_eq!(string_width("中文"), 4);
    assert_eq!(string_width("hi中"), 4);
}

#[test]
fn encode_coding_string_extracts_multibyte_byte8_chars_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"Hello ");
    let mut char_buf = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
    for byte in [0xC3, 0xA9] {
        let len = neovm_value::emacs_char::char_string(
            neovm_value::emacs_char::byte8_to_char(byte),
            &mut char_buf,
        );
        bytes.extend_from_slice(&char_buf[..len]);
    }
    let source = Value::heap_string(neovm_value::heap_types::LispString::from_emacs_bytes(bytes));

    for coding in ["utf-8", "utf-8-emacs", "raw-text", "no-conversion"] {
        let encoded = builtin_encode_coding_string(&[source, Value::symbol(coding)])
            .expect("encode-coding-string should evaluate");
        let ls = encoded
            .as_lisp_string()
            .expect("encode-coding-string should return a string");
        assert_eq!(ls.as_bytes(), b"Hello \xC3\xA9", "{coding}");
        assert!(
            !ls.is_multibyte(),
            "{coding} result should be a unibyte byte string"
        );
    }
}

#[test]
fn nil_coding_string_respects_nocopy_identity() {
    crate::test_utils::init_test_tracing();
    let source = Value::string("abc");

    let encoded_copy =
        builtin_encode_coding_string(&[source, Value::NIL, Value::NIL]).expect("nil coding");
    assert_eq!(encoded_copy.as_utf8_str(), Some("abc"));
    assert!(!neovm_value::value::eq_value(&source, &encoded_copy));

    let encoded_nocopy =
        builtin_encode_coding_string(&[source, Value::NIL, Value::T]).expect("nil coding");
    assert!(neovm_value::value::eq_value(&source, &encoded_nocopy));

    let decoded_copy =
        builtin_decode_coding_string(&[source, Value::NIL, Value::NIL]).expect("nil coding");
    assert_eq!(decoded_copy.as_utf8_str(), Some("abc"));
    assert!(!neovm_value::value::eq_value(&source, &decoded_copy));

    let decoded_nocopy =
        builtin_decode_coding_string(&[source, Value::NIL, Value::T]).expect("nil coding");
    assert!(neovm_value::value::eq_value(&source, &decoded_nocopy));
}

#[test]
fn ascii_coding_string_respects_nocopy_fast_path_identity() {
    crate::test_utils::init_test_tracing();
    let source = Value::string("abc");

    let encoded_copy = builtin_encode_coding_string(&[source, Value::symbol("utf-8"), Value::NIL])
        .expect("utf-8 encode");
    assert_eq!(encoded_copy.as_utf8_str(), Some("abc"));
    assert!(!neovm_value::value::eq_value(&source, &encoded_copy));

    let encoded_nocopy = builtin_encode_coding_string(&[source, Value::symbol("utf-8"), Value::T])
        .expect("utf-8 encode");
    assert!(neovm_value::value::eq_value(&source, &encoded_nocopy));

    let decoded_copy = builtin_decode_coding_string(&[source, Value::symbol("utf-8"), Value::NIL])
        .expect("utf-8 decode");
    assert_eq!(decoded_copy.as_utf8_str(), Some("abc"));
    assert!(!neovm_value::value::eq_value(&source, &decoded_copy));

    let decoded_nocopy = builtin_decode_coding_string(&[source, Value::symbol("utf-8"), Value::T])
        .expect("utf-8 decode");
    assert!(neovm_value::value::eq_value(&source, &decoded_nocopy));
}

#[test]
fn ascii_coding_string_nocopy_allocates_when_eol_conversion_needed() {
    crate::test_utils::init_test_tracing();
    let encode_source = Value::string("a\nb");
    let encoded =
        builtin_encode_coding_string(&[encode_source, Value::symbol("utf-8-dos"), Value::T])
            .expect("utf-8-dos encode");
    assert_eq!(encoded.as_lisp_string().unwrap().as_bytes(), b"a\r\nb");
    assert!(!neovm_value::value::eq_value(&encode_source, &encoded));

    let decode_source = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(
        b"a\r\nb".to_vec(),
    ));
    let decoded =
        builtin_decode_coding_string(&[decode_source, Value::symbol("utf-8-dos"), Value::T])
            .expect("utf-8-dos decode");
    assert_eq!(decoded.as_utf8_str(), Some("a\nb"));
    assert!(!neovm_value::value::eq_value(&decode_source, &decoded));
}

#[test]
fn encode_lisp_string_emacs_internal_uses_utf8_emacs_alias() {
    crate::test_utils::init_test_tracing();
    let text = neovm_value::heap_types::LispString::from_utf8("abc\n");

    assert_eq!(encode_lisp_string(&text, "emacs-internal"), b"abc\n");
    assert_eq!(encode_lisp_string(&text, "emacs-internal-dos"), b"abc\r\n");
}

#[test]
fn decode_latin1_attaches_charset_text_property() {
    crate::test_utils::init_test_tracing();
    let encoded = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xE9,
    ]));
    let decoded = builtin_decode_coding_string(&[encoded, Value::symbol("latin-1")])
        .expect("latin-1 decode should succeed");
    if !decoded.is_string() {
        panic!("decode-coding-string should return a string");
    };
    let props = get_string_text_properties_for_value(decoded)
        .expect("decoded string should be propertized");
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].start, 0);
    assert_eq!(props[0].end, 1);
    assert_eq!(
        props[0].plist,
        Value::list(vec![Value::symbol("charset"), Value::symbol("iso-8859-1")])
    );
}

#[test]
fn decode_latin1_charset_property_spans_ascii_like_gnu() {
    crate::test_utils::init_test_tracing();
    let encoded = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        b'A', 0xE9, b'B',
    ]));
    let decoded = builtin_decode_coding_string(&[encoded, Value::symbol("latin-1")])
        .expect("latin-1 decode should succeed");

    assert_eq!(
        decoded.as_lisp_string().and_then(|s| s.as_utf8_str()),
        Some("AéB")
    );
    let props = get_string_text_properties_for_value(decoded)
        .expect("decoded Latin-1 string should be propertized");
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].start, 0);
    assert_eq!(props[0].end, 3);
    assert_eq!(
        props[0].plist,
        Value::list(vec![Value::symbol("charset"), Value::symbol("iso-8859-1")])
    );
}

#[test]
fn encode_no_conversion_preserves_unibyte_storage_bytes() {
    crate::test_utils::init_test_tracing();
    let source = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xE9,
    ]));
    let encoded = builtin_encode_coding_string(&[source, Value::symbol("no-conversion")]).unwrap();
    if !encoded.is_string() {
        panic!("encode-coding-string should return a string");
    };
    assert!(!encoded.string_is_multibyte());
    let ls = encoded.as_lisp_string().unwrap();
    assert_eq!(ls.as_bytes(), &[0xE9]);
}

#[test]
fn decode_no_conversion_returns_unibyte_bytes_for_non_ascii_input() {
    crate::test_utils::init_test_tracing();
    let encoded =
        builtin_encode_coding_string(&[Value::string("é"), Value::symbol("no-conversion")])
            .expect("encoding should succeed");
    let decoded = builtin_decode_coding_string(&[encoded, Value::symbol("no-conversion")]).unwrap();
    if !decoded.is_string() {
        panic!("decode-coding-string should return a string");
    };
    assert!(!decoded.string_is_multibyte());
    let ls = decoded.as_lisp_string().unwrap();
    assert_eq!(ls.as_bytes(), &[0xC3, 0xA9]);
}

#[test]
fn decode_byte_preserving_ascii_uses_multibyte_fast_path() {
    crate::test_utils::init_test_tracing();
    for coding in ["binary", "no-conversion", "raw-text"] {
        let source = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(
            b"Hello".to_vec(),
        ));
        let decoded =
            builtin_decode_coding_string(&[source, Value::symbol(coding)]).expect("decode");
        assert!(
            decoded.string_is_multibyte(),
            "{coding} should decode ASCII as multibyte"
        );
        assert_eq!(decoded.as_lisp_string().unwrap().as_bytes(), b"Hello");
    }
}

#[test]
fn encoding_utf8() {
    crate::test_utils::init_test_tracing();
    let bytes = encode_string("hello", "utf-8");
    assert_eq!(bytes, b"hello");
    let decoded = decode_bytes(b"hello", "utf-8");
    assert_eq!(decoded, "hello");
}

#[test]
fn encoding_utf8_with_signature_consumes_leading_bom() {
    crate::test_utils::init_test_tracing();
    let decoded = decode_bytes(b"\xEF\xBB\xBF;;; fixture\n", "utf-8-with-signature-unix");
    assert_eq!(decoded, ";;; fixture\n");
}

#[test]
fn encoding_utf8_dos_applies_eol_conversion() {
    crate::test_utils::init_test_tracing();
    let bytes = encode_string("a\nb", "utf-8-dos");
    assert_eq!(bytes, b"a\r\nb");
    let decoded = decode_bytes(b"a\r\nb", "utf-8-dos");
    assert_eq!(decoded, "a\nb");
}

#[test]
fn raw_text_dos_preserves_bytes_but_converts_eol() {
    crate::test_utils::init_test_tracing();
    let encoded =
        builtin_encode_coding_string(&[Value::string("a\nb"), Value::symbol("raw-text-dos")])
            .unwrap();
    if !encoded.is_string() {
        panic!("encode-coding-string should return a string");
    };
    let ls = encoded.as_lisp_string().unwrap();
    assert_eq!(ls.as_bytes(), b"a\r\nb");

    let decoded = builtin_decode_coding_string(&[
        Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(
            b"a\r\nb".to_vec(),
        )),
        Value::symbol("raw-text-dos"),
    ])
    .unwrap();
    if !decoded.is_string() {
        panic!("decode-coding-string should return a string");
    };
    let ls = decoded.as_lisp_string().unwrap();
    assert_eq!(ls.as_bytes(), b"a\nb");
}

#[test]
fn encoding_latin1() {
    crate::test_utils::init_test_tracing();
    let bytes = encode_string("café", "latin-1");
    assert_eq!(bytes.len(), 4); // é maps to 0xe9
    let decoded = decode_bytes(&[0x63, 0x61, 0x66, 0xe9], "latin-1");
    assert_eq!(decoded, "café");
}

#[test]
fn encoding_big5_decodes_generated_leim_dictionary_bytes_like_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(decode_bytes(&[0xa4, 0x40], "big5"), "\u{4e00}");
    assert_eq!(decode_bytes(&[0xa4, 0x40], "chinese-big5-unix"), "\u{4e00}");
    assert_eq!(decode_bytes(&[0xa4, 0x40], "cp950"), "\u{4e00}");
    assert_eq!(
        decode_bytes(&[0xa4, 0x40, b'\r', b'\n'], "big5-dos"),
        "一\n"
    );
    assert_eq!(encode_string("一", "big5"), vec![0xa4, 0x40]);
    assert_eq!(encode_string("一", "chinese-big5-unix"), vec![0xa4, 0x40]);
}

#[test]
fn encoding_gb2312_decodes_generated_leim_dictionary_bytes_like_gnu() {
    crate::test_utils::init_test_tracing();
    assert_eq!(decode_bytes(&[0xd2, 0xbb], "cn-gb-2312"), "一");
    assert_eq!(decode_bytes(&[0xd2, 0xbb], "chinese-iso-8bit-unix"), "一");
    assert_eq!(
        decode_bytes(&[0xd2, 0xbb, b'\r', b'\n'], "gb2312-dos"),
        "一\n"
    );
    assert_eq!(encode_string("一", "cn-gb-2312"), vec![0xd2, 0xbb]);
    assert_eq!(
        encode_string("一", "chinese-iso-8bit-unix"),
        vec![0xd2, 0xbb]
    );
}

#[test]
fn decode_coding_string_big5_marks_charset_like_gnu() {
    crate::test_utils::init_test_tracing();
    let decoded = builtin_decode_coding_string(&[
        Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
            0xa4, 0x40,
        ])),
        Value::symbol("chinese-big5-unix"),
    ])
    .expect("decode-coding-string chinese-big5-unix should succeed");

    assert_eq!(
        decoded.as_lisp_string().and_then(|s| s.as_utf8_str()),
        Some("一")
    );
    let props = get_string_text_properties_for_value(decoded)
        .expect("decoded Big5 string should be propertized");
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].start, 0);
    assert_eq!(props[0].end, 1);
    assert_eq!(
        props[0].plist,
        Value::list(vec![Value::symbol("charset"), Value::symbol("big5")])
    );
}

#[test]
fn decode_coding_string_gb2312_marks_charset_like_gnu() {
    crate::test_utils::init_test_tracing();
    let decoded = builtin_decode_coding_string(&[
        Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
            0xd2, 0xbb,
        ])),
        Value::symbol("cn-gb-2312-unix"),
    ])
    .expect("decode-coding-string cn-gb-2312-unix should succeed");

    assert_eq!(
        decoded.as_lisp_string().and_then(|s| s.as_utf8_str()),
        Some("一")
    );
    let props = get_string_text_properties_for_value(decoded)
        .expect("decoded GB2312 string should be propertized");
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].start, 0);
    assert_eq!(props[0].end, 1);
    assert_eq!(
        props[0].plist,
        Value::list(vec![
            Value::symbol("charset"),
            Value::symbol("chinese-gb2312"),
        ])
    );
}

#[test]
fn decode_coding_string_gb2312_extends_charset_after_first_non_ascii_like_gnu() {
    crate::test_utils::init_test_tracing();
    let decoded = builtin_decode_coding_string(&[
        Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
            b'A', 0xd2, 0xbb, b'B',
        ])),
        Value::symbol("cn-gb-2312-unix"),
    ])
    .expect("decode-coding-string cn-gb-2312-unix should succeed");

    assert_eq!(
        decoded.as_lisp_string().and_then(|s| s.as_utf8_str()),
        Some("A一B")
    );
    let props = get_string_text_properties_for_value(decoded)
        .expect("decoded GB2312 string should be propertized");
    assert_eq!(props.len(), 1);
    assert_eq!(props[0].start, 1);
    assert_eq!(props[0].end, 3);
    assert_eq!(
        props[0].plist,
        Value::list(vec![
            Value::symbol("charset"),
            Value::symbol("chinese-gb2312"),
        ])
    );
}

#[test]
fn glyphless_display() {
    crate::test_utils::init_test_tracing();
    assert_eq!(glyphless_char_display('\x01'), "^A");
    assert_eq!(glyphless_char_display('\x7f'), "^?");
    assert_eq!(glyphless_char_display('\u{FEFF}'), "\\uFEFF");
}

#[test]
fn multibyte_detection() {
    crate::test_utils::init_test_tracing();
    assert!(
        !neovm_value::value::Value::string("hello")
            .as_lisp_string()
            .expect("string")
            .is_multibyte()
    );
    assert!(
        neovm_value::value::Value::string("héllo")
            .as_lisp_string()
            .expect("string")
            .is_multibyte()
    );
    assert!(
        neovm_value::value::Value::string("中文")
            .as_lisp_string()
            .expect("string")
            .is_multibyte()
    );
}

#[test]
fn printable_check() {
    crate::test_utils::init_test_tracing();
    assert!(is_printable('a'));
    assert!(is_printable('中'));
    assert!(!is_printable('\x00'));
    assert!(!is_printable('\x7f'));
}

#[test]
fn decode_iso2022_attaches_charset_property_for_designated_charset() {
    crate::test_utils::init_test_tracing();
    use neovm_value::intern::intern;
    register_test_jis();
    let ascii = intern("ascii");
    // 7-bit ISO-2022 with escape designations (iso-2022-7bit profile).
    let spec = crate::emacs_core::coding::Iso2022Spec {
        initial: [Some(ascii), None, None, None],
        request: vec![],
        reg_usage: (0, 1),
        safe_charsets: None,
        full_support: true,
        flags: enumflags2::BitFlags::from_flag(crate::emacs_core::coding::IsoFlag::SevenBits)
            | crate::emacs_core::coding::IsoFlag::Designation,
    };
    // "X" + ESC$B designation + two dim-2 chars + ESC(B (ascii) + "Y".
    let decoded = decode_via_iso2022(
        b"X\x1b$B$3$s\x1b(BY",
        &spec,
        &[intern("iso-2022")],
        &mut Iso2022DecodeState::default(),
        DosEolLookahead::NotRequired,
    );
    let (bytes, runs) = (decoded.bytes, decoded.runs);
    let text = neovm_value::emacs_char::to_utf8_lossy(&bytes);
    // X + 2 kanji + Y == 4 chars.  The run starts at the first kanji and runs
    // to the end of the text: re-designating G0 back to `ascii` does not close
    // it, because GNU's `decode_coding_iso_2022` only moves `last_id` for a
    // non-ASCII charset.  GNU Emacs 31 decoding the same bytes returns
    // `#("XこんY" 1 4 (charset japanese-jisx0208))`.
    assert_eq!(text.chars().count(), 4);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].start, 1);
    assert_eq!(runs[0].end, 4);
    assert_eq!(runs[0].plist, charset_prop("test-jis"));
}

#[test]
fn iso2022_encoding_boundary_controls_final_ascii_reset() {
    crate::test_utils::init_test_tracing();
    use neovm_value::intern::intern;

    let jis = register_test_jis();
    let spec = crate::emacs_core::coding::Iso2022Spec {
        initial: [Some(intern("ascii")), None, None, None],
        request: vec![],
        reg_usage: (0, 1),
        safe_charsets: None,
        full_support: false,
        flags: enumflags2::BitFlags::from_flag(crate::emacs_core::coding::IsoFlag::SevenBits)
            | crate::emacs_core::coding::IsoFlag::Designation
            | crate::emacs_core::coding::IsoFlag::AsciiAtEol,
    };
    let source = neovm_value::heap_types::LispString::from_utf8("\u{10000}");

    let complete = encode_via_iso2022(
        &source,
        &spec,
        &[intern("ascii"), jis],
        EncodingBoundary::CompleteText,
        &mut CodingEncoderState::default(),
    );
    let file_region = encode_via_iso2022(
        &source,
        &spec,
        &[intern("ascii"), jis],
        EncodingBoundary::FileRegion(CarriageReturn::Literal),
        &mut CodingEncoderState::default(),
    );

    assert_eq!(complete, b"\x1b$B!!\x1b(B");
    assert_eq!(file_region, b"\x1b$B!!");
}

#[test]
fn decode_euc_attaches_charset_property() {
    crate::test_utils::init_test_tracing();
    let jis = register_test_jis();
    // EUC profile: G1 = test-jis, decoded from GR (high-bit) bytes.
    let spec = crate::emacs_core::coding::Iso2022Spec {
        initial: [
            Some(neovm_value::intern::intern("ascii")),
            Some(jis),
            None,
            None,
        ],
        request: vec![],
        reg_usage: (0, 1),
        safe_charsets: None,
        full_support: false,
        flags: enumflags2::BitFlags::empty(),
    };
    // ASCII 'A' then one GR character (0xA4 0xB3 -> GL 0x24 0x33).
    let decoded = decode_via_euc(b"A\xA4\xB3", &spec, DosEolLookahead::NotRequired);
    let (bytes, runs) = (decoded.bytes, decoded.runs);
    let text = neovm_value::emacs_char::to_utf8_lossy(&bytes);
    assert_eq!(text.chars().count(), 2);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].start, 1);
    assert_eq!(runs[0].end, 2);
    assert_eq!(runs[0].plist, charset_prop("test-jis"));
}

#[test]
fn decode_sjis_charset_runs_absorb_ascii_like_gnu() {
    crate::test_utils::init_test_tracing();
    use neovm_value::intern::intern;
    // GNU's `decode_coding_sjis` only moves `last_id`/`last_offset` for a
    // non-ASCII charset, so ASCII characters never close the run being
    // accumulated.  A run ends only where the next *different* non-ASCII
    // charset starts, or at the end of the decoded text - trailing ASCII
    // included.  Real GNU Emacs 31 decoding the equivalent Shift-JIS bytes
    // produces exactly three runs:
    //
    //   #("ABあCDｱｲEFいGH" 2 5 (charset japanese-jisx0208)
    //                      5 9 (charset katakana-jisx0201)
    //                      9 12 (charset japanese-jisx0208))
    let mut kana_args = vec![Value::NIL; 17];
    kana_args[0] = Value::symbol("test-katakana");
    kana_args[1] = Value::fixnum(1);
    kana_args[2] = Value::vector(vec![Value::fixnum(33), Value::fixnum(126)]);
    kana_args[11] = Value::fixnum(0x20000);
    crate::emacs_core::charset::builtin_define_charset_internal(&kana_args).unwrap();
    let jis = register_test_jis();
    let charsets = vec![intern("ascii"), intern("test-katakana"), jis];

    let kanji_one = jis_to_sjis(0x2433);
    let kanji_two = jis_to_sjis(0x2434);
    let input = vec![
        b'A',
        b'B',
        kanji_one.0,
        kanji_one.1,
        b'C',
        b'D',
        0xA1,
        0xA2,
        b'E',
        b'F',
        kanji_two.0,
        kanji_two.1,
        b'G',
        b'H',
    ];
    let decoded = decode_via_sjis(&input, &charsets, DosEolLookahead::NotRequired);
    let (bytes, runs) = (decoded.bytes, decoded.runs);
    let text = neovm_value::emacs_char::to_utf8_lossy(&bytes);
    assert_eq!(text.chars().count(), 12);

    assert_eq!(runs.len(), 3);
    // The first kanji run swallows the following "CD" and stops where the
    // katakana charset takes over.
    assert_eq!((runs[0].start, runs[0].end), (2, 5));
    assert_eq!(runs[0].plist, charset_prop("test-jis"));
    // The katakana run swallows the following "EF".
    assert_eq!((runs[1].start, runs[1].end), (5, 9));
    assert_eq!(runs[1].plist, charset_prop("test-katakana"));
    // The final kanji run reaches the end of the text, trailing "GH" included.
    assert_eq!((runs[2].start, runs[2].end), (9, 12));
    assert_eq!(runs[2].plist, charset_prop("test-jis"));
}

/// GNU `Fdefine_charset_alias` stores the target's attribute vector
/// (charset.c:1296). Rebinding that name replaces only its hash slot.
/// Redefining it overwrites `charset_table[id]` and installs a new vector for
/// that name; the alias keeps the old vector and still decodes through the id.
#[test]
fn charset_alias_keeps_captured_vector_and_redefine_splits_plist() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{
        builtin_charset_id_internal, builtin_charset_plist, builtin_define_charset_alias,
        builtin_define_charset_internal, builtin_iso_charset, charset_decode_char,
        charset_encode_char, reset_charset_registry, set_charset_plist_value,
    };
    use neovm_value::plist::plist_get;
    use neovm_value::value::eq_value;

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            reset_charset_registry();
        }
    }
    let _reset = Reset;
    reset_charset_registry();
    define_test_latin_charset();

    let id_of = |name: &'static str| {
        builtin_charset_id_internal(&[Value::symbol(name)])
            .unwrap()
            .as_int()
            .unwrap()
    };
    let plist_of = |name: &'static str| builtin_charset_plist(&[Value::symbol(name)]).unwrap();
    let prop = |plist: &Value, key: &'static str| plist_get(*plist, &Value::symbol(key));

    builtin_define_charset_alias(&[Value::symbol("probe"), Value::symbol("latin-iso8859-1")])
        .unwrap();
    builtin_define_charset_alias(&[Value::symbol("latin-iso8859-1"), Value::symbol("ascii")])
        .unwrap();
    assert_eq!(id_of("probe"), 5);
    assert_eq!(id_of("latin-iso8859-1"), 0);
    assert!(
        prop(&plist_of("probe"), ":name")
            .unwrap()
            .is_bare_symbol_named("latin-iso8859-1")
    );
    assert!(
        prop(&plist_of("latin-iso8859-1"), ":name")
            .unwrap()
            .is_bare_symbol_named("ascii")
    );

    let define = |offset: i64, final_char: i64, mark: Option<i64>| {
        let mut elems = vec![
            Value::symbol(":name"),
            Value::symbol("redef-x"),
            Value::symbol(":code-offset"),
            Value::fixnum(offset),
            Value::symbol(":iso-final-char"),
            Value::fixnum(final_char),
        ];
        if let Some(mark) = mark {
            elems.push(Value::symbol(":probe-mark"));
            elems.push(Value::fixnum(mark));
        }
        let plist = Value::list(elems);
        let mut args = vec![Value::NIL; 17];
        args[0] = Value::symbol("redef-x");
        args[1] = Value::fixnum(1);
        args[2] = Value::vector(vec![Value::fixnum(33), Value::fixnum(126)]);
        args[5] = Value::fixnum(final_char);
        args[11] = Value::fixnum(offset);
        args[16] = plist;
        builtin_define_charset_internal(&args).unwrap();
    };
    define(500, i64::from(b'9'), None);
    builtin_define_charset_alias(&[Value::symbol("redef-probe"), Value::symbol("redef-x")])
        .unwrap();
    let shared = Value::list(vec![
        Value::symbol(":name"),
        Value::symbol("redef-x"),
        Value::symbol(":code-offset"),
        Value::fixnum(500),
        Value::symbol(":iso-final-char"),
        Value::fixnum(i64::from(b'9')),
        Value::symbol(":probe-mark"),
        Value::fixnum(1),
    ]);
    let pairs = neovm_value::value::list_to_vec(&shared).unwrap();
    let mut stored = Vec::new();
    let mut i = 0;
    while i + 1 < pairs.len() {
        stored.push((
            pairs[i]
                .as_symbol_id(neovm_value::tagged::value::SymbolMode::Bare)
                .unwrap(),
            pairs[i + 1],
        ));
        i += 2;
    }
    set_charset_plist_value(neovm_value::intern::intern("redef-x"), stored, shared);
    let probe_plist = plist_of("redef-probe");
    let base_plist = plist_of("redef-x");
    assert!(eq_value(&probe_plist, &base_plist));
    assert!(eq_value(&probe_plist, &shared));
    assert_eq!(prop(&probe_plist, ":probe-mark").unwrap().as_int(), Some(1));
    assert_eq!(id_of("redef-probe"), id_of("redef-x"));
    let probe = neovm_value::intern::intern("redef-probe");
    let base = neovm_value::intern::intern("redef-x");
    assert_eq!(charset_decode_char(probe, 65), Some(532));
    assert_eq!(charset_decode_char(base, 65), Some(532));

    define(800, i64::from(b'8'), None);
    let probe_plist = plist_of("redef-probe");
    let base_plist = plist_of("redef-x");
    assert!(!eq_value(&probe_plist, &base_plist));
    assert_eq!(id_of("redef-probe"), id_of("redef-x"));
    assert_eq!(
        prop(&probe_plist, ":code-offset").unwrap().as_int(),
        Some(500)
    );
    assert_eq!(
        prop(&base_plist, ":code-offset").unwrap().as_int(),
        Some(800)
    );
    assert_eq!(
        prop(&probe_plist, ":iso-final-char").unwrap().as_int(),
        Some(i64::from(b'9'))
    );
    assert_eq!(
        prop(&base_plist, ":iso-final-char").unwrap().as_int(),
        Some(i64::from(b'8'))
    );
    assert_eq!(prop(&probe_plist, ":probe-mark").unwrap().as_int(), Some(1));
    assert!(prop(&base_plist, ":probe-mark").is_none());
    assert_eq!(charset_decode_char(probe, 65), Some(832));
    assert_eq!(charset_decode_char(base, 65), Some(832));
    assert_eq!(charset_encode_char(probe, 532), None);
    assert_eq!(charset_encode_char(base, 532), None);
    assert_eq!(charset_encode_char(probe, 832), Some(65));
    assert_eq!(charset_encode_char(base, 832), Some(65));
    let iso = |final_char: u8| {
        builtin_iso_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::fixnum(i64::from(final_char)),
        ])
        .unwrap()
    };
    assert!(iso(b'9').is_bare_symbol_named("redef-x"));
    assert!(iso(b'8').is_bare_symbol_named("redef-x"));

    let after = Value::list(vec![
        Value::symbol(":name"),
        Value::symbol("redef-x"),
        Value::symbol(":code-offset"),
        Value::fixnum(800),
        Value::symbol(":after"),
        Value::fixnum(2),
    ]);
    let pairs = neovm_value::value::list_to_vec(&after).unwrap();
    let stored: Vec<_> = pairs
        .chunks(2)
        .map(|pair| {
            (
                pair[0]
                    .as_symbol_id(neovm_value::tagged::value::SymbolMode::Bare)
                    .unwrap(),
                pair[1],
            )
        })
        .collect();
    set_charset_plist_value(base, stored, after);
    assert!(prop(&plist_of("redef-probe"), ":after").is_none());
    assert_eq!(
        prop(&plist_of("redef-x"), ":after").unwrap().as_int(),
        Some(2)
    );
    assert_eq!(
        prop(&plist_of("redef-probe"), ":code-offset")
            .unwrap()
            .as_int(),
        Some(500)
    );
    assert_eq!(charset_decode_char(probe, 65), Some(832));
}

/// ISO-2022 keeps the charset that was in the designation table when the
/// final was declared. An alias of that name does not retarget the bytes.
/// An unknown final, or a charset with no ISO final, is replayed one byte at
/// a time (`invalid_code`), and the table write still stands.
#[test]
fn iso2022_designation_uses_table_identity_and_replays_unsafe() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{
        builtin_declare_equiv_charset, builtin_define_charset_alias,
        builtin_define_charset_internal, builtin_iso_charset, reset_charset_registry,
    };
    use crate::emacs_core::coding::{Iso2022Spec, IsoFlag};
    use neovm_value::intern::intern;

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            reset_charset_registry();
        }
    }
    let _reset = Reset;
    reset_charset_registry();
    define_test_latin_charset();

    let spec = Iso2022Spec {
        initial: [Some(intern("ascii")), None, None, None],
        request: vec![],
        reg_usage: (0, 0),
        safe_charsets: None,
        full_support: true,
        flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits)
            | IsoFlag::Designation
            | IsoFlag::AsciiAtEol,
    };
    let decode = |bytes: &[u8]| {
        decode_via_iso2022(
            bytes,
            &spec,
            &[intern("iso-2022")],
            &mut Iso2022DecodeState::default(),
            DosEolLookahead::NotRequired,
        )
    };

    builtin_declare_equiv_charset(&[
        Value::fixnum(1),
        Value::fixnum(94),
        Value::fixnum(i64::from(b'Z')),
        Value::symbol("latin-iso8859-1"),
    ])
    .unwrap();
    builtin_define_charset_alias(&[Value::symbol("latin-iso8859-1"), Value::symbol("ascii")])
        .unwrap();
    let decoded = decode(b"\x1b(ZA");
    let text = neovm_value::emacs_char::to_utf8_lossy(&decoded.bytes);
    assert_eq!(text, "\u{00C1}");
    assert_eq!(decoded.runs.len(), 1);
    assert_eq!(decoded.runs[0].plist, charset_prop("latin-iso8859-1"));
    assert!(
        builtin_iso_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::fixnum(i64::from(b'Z')),
        ])
        .unwrap()
        .is_bare_symbol_named("latin-iso8859-1")
    );

    let encoded = encode_via_iso2022(
        &neovm_value::heap_types::LispString::from_utf8("\u{00C1}"),
        &spec,
        &[intern("iso-2022")],
        EncodingBoundary::CompleteText,
        &mut CodingEncoderState::default(),
    );
    assert_eq!(encoded, b"\x1b,AA\x1b(B");

    reset_charset_registry();
    let replayed = decode(b"\x1b(Z\\");
    assert_eq!(replayed.bytes, b"\x1b(Z\\");
    assert!(replayed.runs.is_empty());

    builtin_declare_equiv_charset(&[
        Value::fixnum(1),
        Value::fixnum(94),
        Value::fixnum(i64::from(b'Z')),
        Value::symbol("unicode"),
    ])
    .unwrap();
    let no_final = decode(b"\x1b(ZA");
    assert_eq!(no_final.bytes, b"\x1b(ZA");
    assert!(no_final.runs.is_empty());
    assert!(
        builtin_iso_charset(&[
            Value::fixnum(1),
            Value::fixnum(94),
            Value::fixnum(i64::from(b'Z')),
        ])
        .unwrap()
        .is_bare_symbol_named("unicode")
    );

    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("withfinal-probe");
    args[1] = Value::fixnum(1);
    args[2] = Value::vector(vec![Value::fixnum(33), Value::fixnum(126)]);
    args[5] = Value::fixnum(i64::from(b'9'));
    args[11] = Value::fixnum(400);
    builtin_define_charset_internal(&args).unwrap();
    builtin_declare_equiv_charset(&[
        Value::fixnum(1),
        Value::fixnum(94),
        Value::fixnum(i64::from(b'Z')),
        Value::symbol("withfinal-probe"),
    ])
    .unwrap();
    let with_final = decode(b"\x1b(ZA");
    let text = neovm_value::emacs_char::to_utf8_lossy(&with_final.bytes);
    assert_eq!(text, "\u{01B0}");
    assert_eq!(with_final.runs.len(), 1);
    assert_eq!(with_final.runs[0].plist, charset_prop("withfinal-probe"));
}

fn encode_string(s: &str, coding_system: &str) -> Vec<u8> {
    super::encode_string(s, coding_system, EolConversion::Enabled)
}

fn decode_bytes(bytes: &[u8], coding_system: &str) -> String {
    super::decode_bytes(bytes, coding_system, EolConversion::Enabled)
}

fn encode_lisp_string(s: &neovm_value::heap_types::LispString, coding_system: &str) -> Vec<u8> {
    super::encode_lisp_string(s, coding_system, EolConversion::Enabled)
}

/// Register a deterministic dim-2 ISO-2022 charset (`test-jis`, ISO final 'B',
/// OFFSET method) so `charset_decode_char` maps a 2-byte code to a non-ASCII
/// char and `charset_iso2022_designation` recognizes the `$B` designation.
fn register_test_jis() -> neovm_value::intern::SymId {
    use neovm_value::value::Value;
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol("test-jis");
    args[1] = Value::fixnum(2);
    args[2] = Value::vector(vec![
        Value::fixnum(33),
        Value::fixnum(126),
        Value::fixnum(33),
        Value::fixnum(126),
    ]);
    args[5] = Value::fixnum(66); // ISO final 'B'
    args[11] = Value::fixnum(0x10000); // code-offset -> decoded chars are non-ASCII
    crate::emacs_core::charset::builtin_define_charset_internal(&args).unwrap();
    neovm_value::intern::intern("test-jis")
}

fn charset_prop(charset: &str) -> Value {
    Value::list(vec![
        Value::symbol("charset"),
        Value::from_sym_id(neovm_value::intern::intern(charset)),
    ])
}

fn emacs_char_codes(bytes: &[u8]) -> Vec<u32> {
    let mut pos = 0;
    let mut out = Vec::new();
    while pos < bytes.len() {
        let (ch, n) = neovm_value::emacs_char::string_char(&bytes[pos..]);
        if n == 0 {
            break;
        }
        out.push(ch.code());
        pos += n;
    }
    out
}

struct CharsetReset;
impl Drop for CharsetReset {
    fn drop(&mut self) {
        crate::emacs_core::charset::reset_charset_registry();
    }
}

fn define_offset_charset(
    name: &'static str,
    dimension: i64,
    code_space: &[i64],
    final_char: u8,
    offset: i64,
    mark: Option<i64>,
) {
    use crate::emacs_core::charset::builtin_define_charset_internal;
    let mut elems = vec![
        Value::symbol(":name"),
        Value::symbol(name),
        Value::symbol(":code-offset"),
        Value::fixnum(offset),
    ];
    if let Some(mark) = mark {
        elems.push(Value::symbol(":mark"));
        elems.push(Value::fixnum(mark));
    }
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol(name);
    args[1] = Value::fixnum(dimension);
    args[2] = Value::vector(code_space.iter().copied().map(Value::fixnum).collect());
    args[5] = Value::fixnum(i64::from(final_char));
    args[11] = Value::fixnum(offset);
    args[16] = Value::list(elems);
    builtin_define_charset_internal(&args).unwrap();
}

fn iso_charset_name(dimension: i64, chars: i64, final_char: u8) -> Value {
    crate::emacs_core::charset::builtin_iso_charset(&[
        Value::fixnum(dimension),
        Value::fixnum(chars),
        Value::fixnum(i64::from(final_char)),
    ])
    .unwrap()
}

/// GNU `Fdefine_charset_internal` keeps the id and publishes the name used
/// for the redefinition (`charset.c:1114-1154`). Both finals then answer
/// that name from `iso-charset`.
#[test]
fn redefine_through_alias_publishes_the_defining_name() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{
        builtin_charset_id_internal, builtin_charset_plist, builtin_define_charset_alias,
        reset_charset_registry,
    };
    use neovm_value::plist::plist_get;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset("cr-base", 1, &[33, 126], b'9', 100, None);
    builtin_define_charset_alias(&[Value::symbol("cr-probe"), Value::symbol("cr-base")]).unwrap();
    define_offset_charset("cr-probe", 1, &[33, 126], b'8', 200, None);
    assert!(iso_charset_name(1, 94, b'9').is_bare_symbol_named("cr-probe"));
    assert!(iso_charset_name(1, 94, b'8').is_bare_symbol_named("cr-probe"));
    let id = |name: &'static str| {
        builtin_charset_id_internal(&[Value::symbol(name)])
            .unwrap()
            .as_int()
            .unwrap()
    };
    assert_eq!(id("cr-probe"), id("cr-base"));
    let plist = |name: &'static str| builtin_charset_plist(&[Value::symbol(name)]).unwrap();
    assert!(
        plist_get(plist("cr-probe"), &Value::symbol(":name"))
            .unwrap()
            .is_bare_symbol_named("cr-probe")
    );
    assert!(
        plist_get(plist("cr-base"), &Value::symbol(":name"))
            .unwrap()
            .is_bare_symbol_named("cr-base")
    );
}

/// A 96-position code space is a 96-set for both registration and the
/// designation escape. `[33 128]` does not start at 0x20.
#[test]
fn iso2022_emits_96_set_from_code_space_width() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{charset_decode_char, reset_charset_registry};
    use crate::emacs_core::coding::{Iso2022Spec, IsoFlag};
    use neovm_value::intern::intern;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset("cr-wide", 1, &[33, 128], b'W', 0xE000, None);
    assert!(iso_charset_name(1, 96, b'W').is_bare_symbol_named("cr-wide"));
    assert!(iso_charset_name(1, 94, b'W').is_nil());
    let ch = charset_decode_char(intern("cr-wide"), 33).unwrap();
    let spec = Iso2022Spec {
        initial: [Some(intern("ascii")), None, None, None],
        request: vec![],
        reg_usage: (0, 0),
        safe_charsets: None,
        full_support: false,
        flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits)
            | IsoFlag::Designation
            | IsoFlag::AsciiAtEol,
    };
    let encoded = encode_via_iso2022(
        &neovm_value::heap_types::LispString::from_emacs_bytes(
            neovm_value::emacs_char::EmacsChar::from_code(ch as u32)
                .unwrap()
                .to_emacs_bytes(),
        ),
        &spec,
        &[intern("ascii"), intern("cr-wide")],
        EncodingBoundary::CompleteText,
        &mut CodingEncoderState::default(),
    );
    assert_eq!(encoded, b"\x1b,W!\x1b(B");
}

/// `iso-2022-jp` does not list `latin-iso8859-1`, so `ESC ( Z` is replayed.
/// A full-support list still decodes it.
#[test]
fn iso2022_rejects_a_charset_the_coding_system_does_not_list() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_declare_equiv_charset, reset_charset_registry};
    use crate::emacs_core::coding::{Iso2022Spec, IsoFlag};
    use neovm_value::intern::intern;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_test_latin_charset();
    builtin_declare_equiv_charset(&[
        Value::fixnum(1),
        Value::fixnum(94),
        Value::fixnum(i64::from(b'Z')),
        Value::symbol("latin-iso8859-1"),
    ])
    .unwrap();
    let spec = Iso2022Spec {
        initial: [Some(intern("ascii")), None, None, None],
        request: vec![],
        reg_usage: (0, 0),
        safe_charsets: None,
        full_support: false,
        flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits) | IsoFlag::Designation,
    };
    let decode = |list: &[neovm_value::intern::SymId], full: bool| {
        let mut spec = spec.clone();
        spec.full_support = full;
        decode_via_iso2022(
            b"\x1b(ZA",
            &spec,
            list,
            &mut Iso2022DecodeState::default(),
            DosEolLookahead::NotRequired,
        )
    };
    let rejected = decode(&[intern("ascii")], false);
    assert_eq!(rejected.bytes, b"\x1b(ZA");
    let accepted = decode(&[intern("iso-2022")], true);
    assert_eq!(
        neovm_value::emacs_char::to_utf8_lossy(&accepted.bytes),
        "\u{00C1}"
    );
}

/// Dimension 3 reads three positions. GNU's formula validates the third
/// byte and then assembles `c2` twice (coding.c:3911).
#[test]
fn iso2022_reads_three_positions_of_a_dimension_three_charset() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_declare_equiv_charset, reset_charset_registry};
    use crate::emacs_core::coding::{Iso2022Spec, IsoFlag};
    use neovm_value::intern::intern;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset(
        "cr-3d",
        3,
        &[33, 126, 33, 126, 33, 126],
        b'Y',
        0x300000,
        None,
    );
    builtin_declare_equiv_charset(&[
        Value::fixnum(1),
        Value::fixnum(94),
        Value::fixnum(i64::from(b'Y')),
        Value::symbol("cr-3d"),
    ])
    .unwrap();
    let spec = Iso2022Spec {
        initial: [Some(intern("ascii")), None, None, None],
        request: vec![],
        reg_usage: (0, 0),
        safe_charsets: None,
        full_support: true,
        flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits) | IsoFlag::Designation,
    };
    let decode = |bytes: &[u8]| {
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                &spec,
                &[intern("iso-2022")],
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(decode(b"\x1b(Y!!!"), vec![0x300000]);
    assert_eq!(decode(b"\x1b(Y!!A"), vec![0x300000]);
}

/// A control byte is not a continuation. The first graphic byte is replayed
/// and the following escape is decoded on its own.
#[test]
fn iso2022_rejects_a_control_continuation_before_assembly() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_declare_equiv_charset, reset_charset_registry};
    use crate::emacs_core::coding::{Iso2022Spec, IsoFlag};
    use neovm_value::intern::intern;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset("cr-open", 2, &[0, 255, 0, 255], b'X', 0, None);
    builtin_declare_equiv_charset(&[
        Value::fixnum(1),
        Value::fixnum(94),
        Value::fixnum(i64::from(b'X')),
        Value::symbol("cr-open"),
    ])
    .unwrap();
    let spec = Iso2022Spec {
        initial: [Some(intern("ascii")), None, None, None],
        request: vec![],
        reg_usage: (0, 0),
        safe_charsets: None,
        full_support: false,
        flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits) | IsoFlag::Designation,
    };
    let decode = |bytes: &[u8]| {
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                &spec,
                &[intern("ascii"), intern("cr-open")],
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(decode(b"\x1b(XA\x1b(B"), vec![b'A' as u32]);
    assert_eq!(decode(b"\x1b(X!!"), vec![0x2121]);
    // coding.c:3946-3961 resets G0 to ASCII after the rejected byte, so the
    // two bangs are ASCII rather than one character of `cr-open`.
    assert_eq!(decode(b"\x1b(XA\n!!"), vec![65, 10, 33, 33]);
}

fn define_offset_charset_maybe_final(
    name: &'static str,
    dimension: i64,
    code_space: &[i64],
    final_char: Option<u8>,
    offset: i64,
) {
    use crate::emacs_core::charset::builtin_define_charset_internal;
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol(name);
    args[1] = Value::fixnum(dimension);
    args[2] = Value::vector(code_space.iter().copied().map(Value::fixnum).collect());
    if let Some(final_char) = final_char {
        args[5] = Value::fixnum(i64::from(final_char));
    }
    args[11] = Value::fixnum(offset);
    args[16] = Value::list(vec![
        Value::symbol(":name"),
        Value::symbol(name),
        Value::symbol(":code-offset"),
        Value::fixnum(offset),
    ]);
    builtin_define_charset_internal(&args).unwrap();
}

/// GNU `Fset_charset_plist` stores the argument object (`charset.c:1314-1322`).
/// An atom is not a pair list, and a snapshot must still return that object
/// from both names that share the vector.
#[test]
fn charset_snapshot_keeps_an_atom_plist() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{
        builtin_charset_plist, builtin_define_charset_alias, reset_charset_registry,
        restore_charset_registry, set_charset_plist_value, snapshot_charset_registry,
    };
    use neovm_value::intern::intern;
    use neovm_value::value::eq_value;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset("cr-atom", 1, &[33, 126], b'Q', 200, None);
    builtin_define_charset_alias(&[Value::symbol("cr-atom-alias"), Value::symbol("cr-atom")])
        .unwrap();
    set_charset_plist_value(intern("cr-atom"), Vec::new(), Value::fixnum(42));
    let owned = builtin_charset_plist(&[Value::symbol("cr-atom")]).unwrap();
    let alias = builtin_charset_plist(&[Value::symbol("cr-atom-alias")]).unwrap();
    assert_eq!(owned.as_int(), Some(42));
    assert!(eq_value(&owned, &alias));

    let snapshot = snapshot_charset_registry();
    reset_charset_registry();
    restore_charset_registry(snapshot);
    let owned = builtin_charset_plist(&[Value::symbol("cr-atom")]).unwrap();
    let alias = builtin_charset_plist(&[Value::symbol("cr-atom-alias")]).unwrap();
    assert_eq!(owned.as_int(), Some(42));
    assert_eq!(alias.as_int(), Some(42));
    assert!(eq_value(&owned, &alias));
}

/// `coding.c:11041-11057` and `11260-11293` capture charset ids when the
/// coding system is defined. Rebinding the alias afterwards does not change
/// the list, the initial vector, or the request alist.
#[test]
fn iso2022_define_captures_charset_identity() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_define_charset_alias, reset_charset_registry};
    use crate::emacs_core::coding::{
        CodingSystemManager, IsoFlag, builtin_define_coding_system_internal, iso2022_spec,
    };
    use neovm_value::intern::resolve_sym;
    use neovm_value::tagged::value::SymbolMode;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_test_latin_charset();
    builtin_define_charset_alias(&[
        Value::symbol("latin-probe"),
        Value::symbol("latin-iso8859-1"),
    ])
    .unwrap();
    let flags = enumflags2::BitFlags::from_flag(IsoFlag::SevenBits)
        | IsoFlag::Designation
        | IsoFlag::AsciiAtEol
        | IsoFlag::AsciiAtCntl;
    let mut mgr = CodingSystemManager::new();
    builtin_define_coding_system_internal(
        &mut mgr,
        &[
            Value::symbol("cr-iso-alias"),
            Value::char('A'),
            Value::symbol("iso-2022"),
            Value::list(vec![Value::symbol("ascii"), Value::symbol("latin-probe")]),
            Value::T,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::fixnum('?' as i64),
            Value::NIL,
            Value::NIL,
            Value::symbol("unix"),
            Value::vector(vec![
                Value::symbol("ascii"),
                Value::symbol("latin-probe"),
                Value::NIL,
                Value::NIL,
            ]),
            Value::cons(Value::fixnum(0), Value::fixnum(0)),
            Value::list(vec![Value::cons(
                Value::symbol("latin-probe"),
                Value::fixnum(1),
            )]),
            Value::fixnum(i64::from(flags.bits())),
        ],
        SymbolMode::Bare,
    )
    .unwrap();
    let info = mgr.get("cr-iso-alias").expect("coding system");
    let spec = iso2022_spec(&info, SymbolMode::Bare).expect("iso spec");
    assert_eq!(
        info.charset_list
            .iter()
            .map(|id| resolve_sym(*id))
            .collect::<Vec<_>>(),
        vec!["ascii", "latin-iso8859-1"]
    );
    assert_eq!(
        spec.initial[1].map(resolve_sym).as_deref(),
        Some("latin-iso8859-1")
    );
    assert_eq!(resolve_sym(spec.request[0].0), "latin-iso8859-1");
    let list = info.charset_list.clone();
    builtin_define_charset_alias(&[Value::symbol("latin-probe"), Value::symbol("ascii")]).unwrap();
    let decoded = decode_via_iso2022(
        b"\x1b,AA",
        &spec,
        &list,
        &mut Iso2022DecodeState::default(),
        DosEolLookahead::NotRequired,
    );
    assert_eq!(emacs_char_codes(&decoded.bytes), vec![193]);
}

/// Full support copies `Viso_2022_charset_list` when the coding system is
/// defined (`coding.c:11020-11068`). `setup_iso_safe_charsets` then keeps that
/// safe set (`coding.c:2856-2917`), so a charset defined with a final
/// afterwards is rejected. A member captured at define time stays decodable
/// after its final is cleared. The stored `:charset-list` stays the symbol.
#[test]
fn iso2022_full_support_freezes_members_at_define_time() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::reset_charset_registry;
    use crate::emacs_core::coding::{
        CodingSystemManager, IsoFlag, builtin_define_coding_system_internal, iso2022_spec,
    };
    use neovm_value::intern::resolve_sym;
    use neovm_value::tagged::value::SymbolMode;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset_maybe_final("cr-early", 1, &[33, 126], Some(b'Z'), 200);
    let flags = enumflags2::BitFlags::from_flag(IsoFlag::SevenBits)
        | IsoFlag::Designation
        | IsoFlag::AsciiAtEol
        | IsoFlag::AsciiAtCntl;
    let mut mgr = CodingSystemManager::new();
    builtin_define_coding_system_internal(
        &mut mgr,
        &[
            Value::symbol("cr-iso-early"),
            Value::char('Q'),
            Value::symbol("iso-2022"),
            Value::symbol("iso-2022"),
            Value::T,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::fixnum('?' as i64),
            Value::NIL,
            Value::NIL,
            Value::symbol("unix"),
            Value::vector(vec![
                Value::symbol("ascii"),
                Value::NIL,
                Value::NIL,
                Value::NIL,
            ]),
            Value::cons(Value::fixnum(0), Value::fixnum(0)),
            Value::NIL,
            Value::fixnum(i64::from(flags.bits())),
        ],
        SymbolMode::Bare,
    )
    .unwrap();
    let info = mgr.get("cr-iso-early").expect("coding system");
    assert_eq!(
        info.charset_list
            .iter()
            .map(|id| resolve_sym(*id))
            .collect::<Vec<_>>(),
        vec!["iso-2022"]
    );
    let spec = iso2022_spec(&info, SymbolMode::Bare).expect("iso spec");
    let list = info.charset_list.clone();
    define_offset_charset_maybe_final("cr-early", 1, &[33, 126], None, 500);
    define_offset_charset_maybe_final("cr-after", 1, &[33, 126], Some(b'Q'), 900);
    let decode = |bytes: &[u8]| {
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                &spec,
                &list,
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(decode(b"\x1b(ZA"), vec![532]);
    assert_eq!(decode(b"\x1b(QA"), vec![27, 40, 81, 65]);
}

fn charset_define_args(
    name: &'static str,
    code_space: &[i64],
    final_char: Value,
    max_code: Option<i64>,
    mule_id: Option<i64>,
    offset: i64,
) -> Vec<Value> {
    let mut args = vec![Value::NIL; 17];
    args[0] = Value::symbol(name);
    args[1] = Value::fixnum(1);
    args[2] = Value::vector(code_space.iter().copied().map(Value::fixnum).collect());
    if let Some(max_code) = max_code {
        args[4] = Value::fixnum(max_code);
    }
    args[5] = final_char;
    if let Some(mule_id) = mule_id {
        args[7] = Value::fixnum(mule_id);
    }
    args[11] = Value::fixnum(offset);
    args[16] = Value::list(vec![
        Value::symbol(":name"),
        Value::symbol(name),
        Value::symbol(":code-offset"),
        Value::fixnum(offset),
    ]);
    args
}

fn install_iso2022(
    mgr: &mut crate::emacs_core::coding::CodingSystemManager,
    name: &'static str,
    charset_list: Value,
    initial: Vec<Value>,
    reg_usage: (i64, i64),
    single_shift: bool,
) -> (
    crate::emacs_core::coding::Iso2022Spec,
    Vec<neovm_value::intern::SymId>,
) {
    use crate::emacs_core::coding::{IsoFlag, builtin_define_coding_system_internal, iso2022_spec};
    use neovm_value::tagged::value::SymbolMode;

    let mut flags = enumflags2::BitFlags::from_flag(IsoFlag::SevenBits) | IsoFlag::Designation;
    if single_shift {
        flags |= IsoFlag::SingleShift;
    }
    builtin_define_coding_system_internal(
        mgr,
        &[
            Value::symbol(name),
            Value::char('Q'),
            Value::symbol("iso-2022"),
            charset_list,
            Value::T,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::fixnum('?' as i64),
            Value::NIL,
            Value::NIL,
            Value::symbol("unix"),
            Value::vector(initial),
            Value::cons(Value::fixnum(reg_usage.0), Value::fixnum(reg_usage.1)),
            Value::NIL,
            Value::fixnum(i64::from(flags.bits())),
        ],
        SymbolMode::Bare,
    )
    .unwrap();
    let info = mgr.get(name).expect("coding system");
    let spec = iso2022_spec(&info, SymbolMode::Bare).expect("iso spec");
    let list = info.charset_list.clone();
    (spec, list)
}

fn assert_signal(result: neovm_value::error::EvalResult, symbol: &str, data: Vec<Value>) {
    match result.kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), symbol);
            assert_eq!(sig.data, data);
        }
        other => panic!("expected {symbol} signal, got {other:?}"),
    }
}

/// `charset.c:967-975` rejects a final outside `'0'..=127` before any
/// registry write. `nil` is stored and does not join. A failed redefinition
/// leaves the previous mapping in place.
#[test]
fn iso2022_rejects_an_invalid_final_before_mutation() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{
        builtin_define_charset_internal, charset_decode_char, charset_defined_identity,
        charset_iso2022_member, reset_charset_registry,
    };
    use neovm_value::intern::intern;

    let _reset = CharsetReset;
    reset_charset_registry();
    let define = |name: &'static str, final_char: Value| {
        builtin_define_charset_internal(&charset_define_args(
            name,
            &[33, 126],
            final_char,
            None,
            None,
            200,
        ))
    };
    assert_signal(
        define("cr-bad", Value::fixnum(-1)),
        "error",
        vec![Value::string("Invalid iso-final-char: -1")],
    );
    assert!(charset_defined_identity(intern("cr-bad")).is_none());
    assert_signal(
        define("cr-47", Value::fixnum(47)),
        "error",
        vec![Value::string("Invalid iso-final-char: 47")],
    );
    assert_signal(
        define("cr-128", Value::fixnum(128)),
        "error",
        vec![Value::string("Invalid iso-final-char: 128")],
    );
    assert_signal(
        define("cr-float", Value::make_float(1.0)),
        "wrong-type-argument",
        vec![Value::symbol("fixnump"), Value::make_float(1.0)],
    );

    define("cr-nil", Value::NIL).unwrap();
    let nil_id = charset_defined_identity(intern("cr-nil")).expect("nil final stored");
    assert!(!charset_iso2022_member(nil_id));
    define("cr-zero", Value::fixnum(i64::from(b'0'))).unwrap();
    assert!(charset_iso2022_member(
        charset_defined_identity(intern("cr-zero")).unwrap()
    ));
    define("cr-127", Value::fixnum(127)).unwrap();
    assert!(charset_iso2022_member(
        charset_defined_identity(intern("cr-127")).unwrap()
    ));

    define("cr-keep", Value::fixnum(i64::from(b'Z'))).unwrap();
    assert_signal(
        define("cr-keep", Value::fixnum(-1)),
        "error",
        vec![Value::string("Invalid iso-final-char: -1")],
    );
    assert_eq!(charset_decode_char(intern("cr-keep"), 65), Some(232));
}

/// `coding.c:11017-11031` matches the marker symbols before charset lookup.
/// An alias of `iso-2022` does not turn the marker into that charset, and the
/// same guard covers `emacs-mule`.
#[test]
fn iso2022_marker_is_not_captured_as_a_charset() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_define_charset_alias, reset_charset_registry};
    use crate::emacs_core::coding::{CodingSystemManager, builtin_define_coding_system_internal};
    use neovm_value::intern::resolve_sym;
    use neovm_value::tagged::value::SymbolMode;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_test_latin_charset();
    builtin_define_charset_alias(&[Value::symbol("iso-2022"), Value::symbol("ascii")]).unwrap();
    builtin_define_charset_alias(&[Value::symbol("emacs-mule"), Value::symbol("ascii")]).unwrap();
    let mut mgr = CodingSystemManager::new();
    let (spec, list) = install_iso2022(
        &mut mgr,
        "cr-iso-mark",
        Value::symbol("iso-2022"),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 0),
        false,
    );
    assert_eq!(
        list.iter().map(|id| resolve_sym(*id)).collect::<Vec<_>>(),
        vec!["iso-2022"]
    );
    assert!(spec.safe_charsets.is_some());
    let decoded = decode_via_iso2022(
        b"\x1b,AA",
        &spec,
        &list,
        &mut Iso2022DecodeState::default(),
        DosEolLookahead::NotRequired,
    );
    assert_eq!(emacs_char_codes(&decoded.bytes), vec![193]);

    let mut bad = vec![Value::NIL; 13];
    bad[0] = Value::symbol("cr-not-iso");
    bad[1] = Value::char('U');
    bad[2] = Value::symbol("utf-8");
    bad[3] = Value::symbol("iso-2022");
    assert_signal(
        builtin_define_coding_system_internal(&mut mgr, &bad, SymbolMode::Bare),
        "error",
        vec![Value::string("Invalid charset-list")],
    );

    let mut mule = vec![Value::NIL; 13];
    mule[0] = Value::symbol("cr-mule-mark");
    mule[1] = Value::char('M');
    mule[2] = Value::symbol("emacs-mule");
    mule[3] = Value::symbol("emacs-mule");
    builtin_define_coding_system_internal(&mut mgr, &mule, SymbolMode::Bare).unwrap();
    let mule_list = &mgr.get("cr-mule-mark").unwrap().charset_list;
    assert_eq!(
        mule_list
            .iter()
            .map(|id| resolve_sym(*id))
            .collect::<Vec<_>>(),
        vec!["emacs-mule"]
    );
}

/// `coding.c:11040-11060`. A one-element list is not `EQ` to the symbol
/// `iso-2022`. The list captures that charset alone. The symbol stays the
/// full-support marker, so an alias of the name cannot swallow it.
#[test]
fn iso2022_list_is_not_the_bare_marker() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::reset_charset_registry;
    use crate::emacs_core::coding::CodingSystemManager;
    use neovm_value::intern::resolve_sym;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_test_latin_charset();
    define_offset_charset("iso-2022", 1, &[33, 126], b'Q', 900, None);
    let mut mgr = CodingSystemManager::new();
    let (listed, listed_names) = install_iso2022(
        &mut mgr,
        "cr-list",
        Value::list(vec![Value::symbol("iso-2022")]),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 4),
        false,
    );
    let (bare, bare_names) = install_iso2022(
        &mut mgr,
        "cr-bare",
        Value::symbol("iso-2022"),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 0),
        false,
    );
    assert_eq!(
        listed_names
            .iter()
            .map(|id| resolve_sym(*id))
            .collect::<Vec<_>>(),
        vec!["iso-2022"]
    );
    assert_eq!(
        bare_names
            .iter()
            .map(|id| resolve_sym(*id))
            .collect::<Vec<_>>(),
        vec!["iso-2022"]
    );
    let decode = |spec: &crate::emacs_core::coding::Iso2022Spec,
                  list: &[neovm_value::intern::SymId],
                  bytes: &[u8]| {
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                spec,
                list,
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(decode(&listed, &listed_names, b"\x1b(QA"), vec![932]);
    assert_eq!(
        decode(&listed, &listed_names, b"\x1b,AA"),
        vec![27, 44, 65, 65]
    );
    assert_eq!(decode(&bare, &bare_names, b"\x1b(QA"), vec![932]);
    assert_eq!(decode(&bare, &bare_names, b"\x1b,AA"), vec![193]);
}

/// `CHECK_CHARSET_GET_CHARSET` (`charset.h:365-399`) rejects an explicit
/// entry that is not a defined charset. `coding.c:11049-11055` then rejects
/// an iso-2022 charset with no final, and the emacs-mule half of that
/// ternary rejects a charset with no mule id.
#[test]
fn iso2022_explicit_list_rejects_unknown_and_unfinaled_charsets() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_define_charset_internal, reset_charset_registry};
    use crate::emacs_core::coding::{CodingSystemManager, builtin_define_coding_system_internal};
    use neovm_value::tagged::value::SymbolMode;

    let _reset = CharsetReset;
    reset_charset_registry();
    let mut mgr = CodingSystemManager::new();
    let define = |mgr: &mut CodingSystemManager,
                  name: &'static str,
                  coding_type: &'static str,
                  list: Value| {
        builtin_define_coding_system_internal(
            mgr,
            &[
                Value::symbol(name),
                Value::char('Q'),
                Value::symbol(coding_type),
                list,
                Value::T,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::fixnum('?' as i64),
                Value::NIL,
                Value::NIL,
                Value::symbol("unix"),
                Value::vector(vec![
                    Value::symbol("ascii"),
                    Value::NIL,
                    Value::NIL,
                    Value::NIL,
                ]),
                Value::cons(Value::fixnum(0), Value::fixnum(4)),
                Value::NIL,
                Value::fixnum(0x48),
            ],
            SymbolMode::Bare,
        )
    };
    assert_signal(
        define(
            &mut mgr,
            "cr-missing",
            "iso-2022",
            Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-missing")]),
        ),
        "wrong-type-argument",
        vec![Value::symbol("charsetp"), Value::symbol("cr-missing")],
    );
    assert_signal(
        define(
            &mut mgr,
            "cr-nonsym",
            "iso-2022",
            Value::list(vec![Value::symbol("ascii"), Value::fixnum(1)]),
        ),
        "wrong-type-argument",
        vec![Value::symbol("charsetp"), Value::fixnum(1)],
    );
    builtin_define_charset_internal(&charset_define_args(
        "cr-nofinal",
        &[33, 126],
        Value::NIL,
        None,
        None,
        100,
    ))
    .unwrap();
    let curved = "Can\u{2019}t handle charset \u{2018}cr-nofinal\u{2019}";
    assert_signal(
        define(
            &mut mgr,
            "cr-nofinal-cs",
            "iso-2022",
            Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-nofinal")]),
        ),
        "error",
        vec![Value::string(curved)],
    );
    let mule_curved = "Can\u{2019}t handle charset \u{2018}cr-nofinal\u{2019}";
    assert_signal(
        define(
            &mut mgr,
            "cr-nomule-cs",
            "emacs-mule",
            Value::list(vec![Value::symbol("cr-nofinal")]),
        ),
        "error",
        vec![Value::string(mule_curved)],
    );
}

/// `coding.c:2868-2874` and `charset.c:2218`. `set-charset-priority` replaces
/// `Viso_2022_charset_list`. The next use of a full-support system copies
/// that live list and then keeps the copy, so a later append stays out.
/// An explicit list never refreshes.
#[test]
fn iso2022_priority_refreshes_only_full_support() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_set_charset_priority, reset_charset_registry};
    use crate::emacs_core::coding::{CodingSystemManager, iso2022_spec};
    use neovm_value::tagged::value::SymbolMode;

    let _reset = CharsetReset;
    reset_charset_registry();
    let mut mgr = CodingSystemManager::new();
    install_iso2022(
        &mut mgr,
        "cr-full",
        Value::symbol("iso-2022"),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 0),
        false,
    );
    define_offset_charset("cr-z", 1, &[33, 126], b'Z', 900, None);
    let decode = |bytes: &[u8]| {
        let info = mgr.get("cr-full").unwrap();
        let spec = iso2022_spec(&info, SymbolMode::Bare).unwrap();
        let list = info.charset_list.clone();
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                &spec,
                &list,
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(decode(b"\x1b(ZA"), vec![27, 40, 90, 65]);
    builtin_set_charset_priority(&[Value::symbol("cr-z")]).unwrap();
    assert_eq!(decode(b"\x1b(ZA"), vec![932]);
    define_offset_charset("cr-y", 1, &[33, 126], b'Y', 700, None);
    assert_eq!(decode(b"\x1b(YA"), vec![27, 40, 89, 65]);

    define_offset_charset("cr-w", 1, &[33, 126], b'W', 500, None);
    install_iso2022(
        &mut mgr,
        "cr-rest",
        Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-w")]),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 4),
        false,
    );
    define_offset_charset("cr-v", 1, &[33, 126], b'V', 300, None);
    builtin_set_charset_priority(&[Value::symbol("cr-v")]).unwrap();
    let info = mgr.get("cr-rest").unwrap();
    let spec = iso2022_spec(&info, SymbolMode::Bare).unwrap();
    let list = info.charset_list.clone();
    let rest = |bytes: &[u8]| {
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                &spec,
                &list,
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(rest(b"\x1b(WA"), vec![532]);
    assert_eq!(rest(b"\x1b(VA"), vec![27, 40, 86, 65]);
}

/// `coding.c:3721-3725`. 8-bit level 4 accepts a GL single-shift lead.
/// 8-bit level 4A accepts only a GR lead. A control lead is rejected in both.
#[test]
fn iso2022_level4_accepts_a_gl_single_shift_lead() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::reset_charset_registry;
    use crate::emacs_core::coding::{
        CodingSystemManager, builtin_define_coding_system_internal, iso2022_spec,
    };
    use neovm_value::tagged::value::SymbolMode;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset_maybe_final("cr-ss", 2, &[0, 255, 0, 255], Some(b'Y'), 0);
    let mut mgr = CodingSystemManager::new();
    let install = |mgr: &mut CodingSystemManager, name: &'static str, level4: bool| {
        let mut bits: i64 = 0x40 | 0x20;
        if level4 {
            bits |= 0x20000;
        }
        builtin_define_coding_system_internal(
            mgr,
            &[
                Value::symbol(name),
                Value::char('Q'),
                Value::symbol("iso-2022"),
                Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-ss")]),
                Value::T,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::NIL,
                Value::fixnum('?' as i64),
                Value::NIL,
                Value::NIL,
                Value::symbol("unix"),
                Value::vector(vec![
                    Value::symbol("ascii"),
                    Value::NIL,
                    Value::symbol("cr-ss"),
                    Value::NIL,
                ]),
                Value::cons(Value::fixnum(0), Value::fixnum(4)),
                Value::NIL,
                Value::fixnum(bits),
            ],
            SymbolMode::Bare,
        )
        .unwrap();
    };
    install(&mut mgr, "cr-l4", true);
    install(&mut mgr, "cr-l4a", false);
    let decode = |name: &str, bytes: &[u8]| {
        let info = mgr.get(name).unwrap();
        let spec = iso2022_spec(&info, SymbolMode::Bare).unwrap();
        let list = info.charset_list.clone();
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                &spec,
                &list,
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(decode("cr-l4", b"\x1bN!!"), vec![8481]);
    assert_eq!(decode("cr-l4a", b"\x1bN!!"), vec![27, 78, 33, 33]);
    assert_eq!(decode("cr-l4", b"\x1bN\n!"), vec![27, 78, 10, 33]);
    assert_eq!(decode("cr-l4", &[0x8E, b'!', b'!']), vec![8481]);
    assert_eq!(decode("cr-l4a", &[0x8E, 0xA1, 0xA1]), vec![8481]);
}

/// `coding.c:3601-3602` and `11713-11714`. An unhandled C1 byte is
/// `invalid_code` before graphic lookup, so G0 returns to ASCII.
#[test]
fn iso2022_c1_resets_g0_before_the_next_graphic() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_define_charset_internal, reset_charset_registry};
    use crate::emacs_core::coding::{
        CodingSystemManager, builtin_define_coding_system_internal, iso2022_spec,
    };
    use neovm_value::tagged::value::SymbolMode;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_test_latin_charset();
    builtin_define_charset_internal(&charset_define_args(
        "cr-g0",
        &[33, 126],
        Value::fixnum(i64::from(b'Z')),
        Some(65),
        None,
        200,
    ))
    .unwrap();
    let mut mgr = CodingSystemManager::new();
    builtin_define_coding_system_internal(
        &mut mgr,
        &[
            Value::symbol("cr-8"),
            Value::char('Q'),
            Value::symbol("iso-2022"),
            Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-g0")]),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::fixnum('?' as i64),
            Value::NIL,
            Value::NIL,
            Value::symbol("unix"),
            Value::vector(vec![
                Value::symbol("cr-g0"),
                Value::symbol("latin-iso8859-1"),
                Value::NIL,
                Value::NIL,
            ]),
            Value::cons(Value::fixnum(0), Value::fixnum(1)),
            Value::NIL,
            Value::fixnum(0x40),
        ],
        SymbolMode::Bare,
    )
    .unwrap();
    // coding.c:11271-11329. An iso-8-1 system whose G0 is not
    // ASCII-compatible stays incompatible, so a pure-ASCII string still
    // runs the ISO-2022 decoder.
    assert!(!mgr.is_ascii_compatible("cr-8", SymbolMode::Bare));
    let info = mgr.get("cr-8").unwrap();
    let spec = iso2022_spec(&info, SymbolMode::Bare).unwrap();
    let list = info.charset_list.clone();
    let decode = |bytes: &[u8]| {
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                &spec,
                &list,
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(decode(&[0x81, b'A']), vec![4194177, 65]);
    assert_eq!(decode(&[0x9B, b'A']), vec![4194203, 65]);
    assert_eq!(decode(b"~A"), vec![126, 232]);
}

/// `encode_designation_at_bol` (`coding.c:4312-4360`) emits a G0 designation
/// before the first graphic. GNU segfaults when `designation` is also set,
/// so this lock is the single-character case both flags produce: register 0,
/// safe byte 0, one 94-set character. A multi-register lookahead split is
/// not attested.
#[test]
fn iso2022_designate_at_bol_matches_the_single_character_encode() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{charset_decode_char, reset_charset_registry};
    use crate::emacs_core::coding::{Iso2022Spec, IsoFlag};
    use neovm_value::intern::intern;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset("cr-bol", 1, &[33, 126], b'Z', 0xE000, None);
    let ch = charset_decode_char(intern("cr-bol"), 65).unwrap();
    assert_eq!(ch, 57376);
    let spec = Iso2022Spec {
        initial: [Some(intern("ascii")), None, None, None],
        request: vec![],
        reg_usage: (0, 4),
        safe_charsets: Some(vec![intern("ascii"), intern("cr-bol")]),
        full_support: false,
        flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits) | IsoFlag::Designation,
    };
    let encode = |spec: &Iso2022Spec| {
        encode_via_iso2022(
            &neovm_value::heap_types::LispString::from_emacs_bytes(
                neovm_value::emacs_char::EmacsChar::from_code(ch as u32)
                    .unwrap()
                    .to_emacs_bytes(),
            ),
            spec,
            &[intern("ascii"), intern("cr-bol")],
            EncodingBoundary::CompleteText,
            &mut CodingEncoderState::default(),
        )
    };
    let off = encode(&spec);
    let mut on = spec.clone();
    on.flags |= IsoFlag::DesignateAtBol;
    assert_eq!(off, b"\x1b(ZA");
    assert_eq!(encode(&on), off);
}

/// Two charsets may share an `:emacs-mule-id` (`charset.c:11048`). Each
/// coding system captures its own name, so each escape decodes on its own
/// system and is replayed on the other.
#[test]
fn iso2022_duplicate_mule_id_keeps_each_charset() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_define_charset_internal, reset_charset_registry};
    use crate::emacs_core::coding::CodingSystemManager;

    let _reset = CharsetReset;
    reset_charset_registry();
    for (name, final_char, offset) in [("cr-a", b'Z', 200), ("cr-b", b'Y', 400)] {
        builtin_define_charset_internal(&charset_define_args(
            name,
            &[33, 126],
            Value::fixnum(i64::from(final_char)),
            None,
            Some(200),
            offset,
        ))
        .unwrap();
    }
    let mut mgr = CodingSystemManager::new();
    let (spec_a, list_a) = install_iso2022(
        &mut mgr,
        "cr-iso-a",
        Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-a")]),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 0),
        false,
    );
    let (spec_b, list_b) = install_iso2022(
        &mut mgr,
        "cr-iso-b",
        Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-b")]),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 0),
        false,
    );
    let decode = |spec: &crate::emacs_core::coding::Iso2022Spec,
                  list: &[neovm_value::intern::SymId],
                  bytes: &[u8]| {
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                spec,
                list,
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(decode(&spec_a, &list_a, b"\x1b(ZA"), vec![232]);
    assert_eq!(decode(&spec_b, &list_b, b"\x1b(YA"), vec![432]);
    assert_eq!(decode(&spec_b, &list_b, b"\x1b(ZA"), vec![27, 40, 90, 65]);
    assert_eq!(decode(&spec_a, &list_a, b"\x1b(YA"), vec![27, 40, 89, 65]);
}

/// A restricted list snapshots every listed identity (`coding.c:11064-11068`).
/// Clearing the final and widening the code space afterwards still decodes
/// with the new mapping. The reg-usage width check does not revoke it.
#[test]
fn iso2022_restricted_list_keeps_define_time_eligibility() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_define_charset_internal, reset_charset_registry};
    use crate::emacs_core::coding::CodingSystemManager;

    let _reset = CharsetReset;
    reset_charset_registry();
    builtin_define_charset_internal(&charset_define_args(
        "cr-94",
        &[33, 126],
        Value::fixnum(i64::from(b'Z')),
        None,
        None,
        200,
    ))
    .unwrap();
    let mut mgr = CodingSystemManager::new();
    let (spec, list) = install_iso2022(
        &mut mgr,
        "cr-iso-r",
        Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-94")]),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 4),
        false,
    );
    builtin_define_charset_internal(&charset_define_args(
        "cr-94",
        &[32, 127],
        Value::NIL,
        None,
        None,
        500,
    ))
    .unwrap();
    let decoded = emacs_char_codes(
        &decode_via_iso2022(
            b"\x1b(ZA",
            &spec,
            &list,
            &mut Iso2022DecodeState::default(),
            DosEolLookahead::NotRequired,
        )
        .bytes,
    );
    assert_eq!(decoded, vec![533]);
}

/// A 96-set listed at define time is safe even when `reg96` is 4
/// (`coding.c:11064-11068`). Encode still uses the 96-set escape on G0.
#[test]
fn iso2022_listed_96_set_stays_safe_when_reg96_is_unset() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_define_charset_internal, reset_charset_registry};
    use crate::emacs_core::coding::CodingSystemManager;

    let _reset = CharsetReset;
    reset_charset_registry();
    builtin_define_charset_internal(&charset_define_args(
        "cr-96",
        &[32, 127],
        Value::fixnum(i64::from(b'Q')),
        None,
        None,
        900,
    ))
    .unwrap();
    let mut mgr = CodingSystemManager::new();
    let (spec, list) = install_iso2022(
        &mut mgr,
        "cr-iso-96",
        Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-96")]),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 4),
        false,
    );
    let decoded = emacs_char_codes(
        &decode_via_iso2022(
            b"\x1b,QA",
            &spec,
            &list,
            &mut Iso2022DecodeState::default(),
            DosEolLookahead::NotRequired,
        )
        .bytes,
    );
    assert_eq!(decoded, vec![933]);
    let encoded = encode_via_iso2022(
        &neovm_value::heap_types::LispString::from_emacs_bytes(
            neovm_value::emacs_char::EmacsChar::from_code(933)
                .unwrap()
                .to_emacs_bytes(),
        ),
        &spec,
        &list,
        EncodingBoundary::CompleteText,
        &mut CodingEncoderState::default(),
    );
    assert_eq!(encoded, b"\x1b,QA");
}

/// `coding.c:3721-3725` rejects a single-shift lead in C0 before reading the
/// rest of the character. A graphic lead still decodes.
#[test]
fn iso2022_single_shift_rejects_a_control_lead() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::reset_charset_registry;
    use crate::emacs_core::coding::CodingSystemManager;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset("cr-ss", 2, &[0, 255, 0, 255], b'Y', 0, None);
    let mut mgr = CodingSystemManager::new();
    let (spec, list) = install_iso2022(
        &mut mgr,
        "cr-iso-ss",
        Value::symbol("iso-2022"),
        vec![
            Value::symbol("ascii"),
            Value::NIL,
            Value::symbol("cr-ss"),
            Value::NIL,
        ],
        (0, 0),
        true,
    );
    let decode = |bytes: &[u8]| {
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                &spec,
                &list,
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };
    assert_eq!(decode(b"\x1bN!!"), vec![0x2121]);
    assert_eq!(decode(b"\x1bN\n!"), vec![27, 78, 10, 33]);
}

/// A complete graphic unit with no mapping emits every consumed byte and
/// leaves G0 on that charset (`coding.c:3916-3926`).
#[test]
fn iso2022_unmapped_graphic_keeps_g0() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_define_charset_internal, reset_charset_registry};
    use crate::emacs_core::coding::CodingSystemManager;

    let _reset = CharsetReset;
    reset_charset_registry();
    builtin_define_charset_internal(&charset_define_args(
        "cr-map",
        &[33, 126],
        Value::fixnum(i64::from(b'Z')),
        Some(65),
        None,
        200,
    ))
    .unwrap();
    let mut mgr = CodingSystemManager::new();
    let (spec, list) = install_iso2022(
        &mut mgr,
        "cr-iso-map",
        Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-map")]),
        vec![Value::symbol("cr-map"), Value::NIL, Value::NIL, Value::NIL],
        (0, 0),
        false,
    );
    let decoded = emacs_char_codes(
        &decode_via_iso2022(
            b"~A",
            &spec,
            &list,
            &mut Iso2022DecodeState::default(),
            DosEolLookahead::NotRequired,
        )
        .bytes,
    );
    assert_eq!(decoded, vec![126, 232]);
}

/// Loadup drops the full-support snapshot and leaves an explicit list frozen.
#[test]
fn release_preloaded_iso2022_drops_only_the_full_support_snapshot() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::reset_charset_registry;
    use crate::emacs_core::coding::CodingSystemManager;
    use neovm_value::tagged::value::SymbolMode;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset_maybe_final("cr-early", 1, &[33, 126], Some(b'Z'), 200);
    let mut mgr = CodingSystemManager::new();
    let (full, _) = install_iso2022(
        &mut mgr,
        "cr-iso-full",
        Value::symbol("iso-2022"),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 0),
        false,
    );
    let (restricted, _) = install_iso2022(
        &mut mgr,
        "cr-iso-kept",
        Value::list(vec![Value::symbol("ascii"), Value::symbol("cr-early")]),
        vec![Value::symbol("ascii"), Value::NIL, Value::NIL, Value::NIL],
        (0, 0),
        false,
    );
    assert!(full.safe_charsets.is_some());
    assert!(restricted.safe_charsets.is_some());
    mgr.release_preloaded_iso2022_safe_sets();
    let full =
        crate::emacs_core::coding::iso2022_spec(&mgr.get("cr-iso-full").unwrap(), SymbolMode::Bare)
            .unwrap();
    let restricted =
        crate::emacs_core::coding::iso2022_spec(&mgr.get("cr-iso-kept").unwrap(), SymbolMode::Bare)
            .unwrap();
    assert!(full.safe_charsets.is_none());
    assert!(restricted.safe_charsets.is_some());
}

/// A charset that joined `Viso_2022_charset_list` stays decodable after a
/// redefinition clears its final (`charset.c:1163-1168`). One that never had
/// a final, and one that gained a final only on a later definition, replay.
#[test]
fn iso2022_membership_follows_the_first_definition() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{builtin_declare_equiv_charset, reset_charset_registry};
    use crate::emacs_core::coding::{Iso2022Spec, IsoFlag};
    use neovm_value::intern::intern;

    let _reset = CharsetReset;
    reset_charset_registry();
    let full = |bytes: &[u8]| {
        let spec = Iso2022Spec {
            initial: [Some(intern("ascii")), None, None, None],
            request: vec![],
            reg_usage: (0, 0),
            safe_charsets: None,
            full_support: true,
            flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits) | IsoFlag::Designation,
        };
        emacs_char_codes(
            &decode_via_iso2022(
                bytes,
                &spec,
                &[intern("iso-2022")],
                &mut Iso2022DecodeState::default(),
                DosEolLookahead::NotRequired,
            )
            .bytes,
        )
    };

    define_offset_charset_maybe_final("cr-z", 1, &[33, 126], Some(b'Z'), 200);
    define_offset_charset_maybe_final("cr-z", 1, &[33, 126], None, 500);
    assert_eq!(full(b"\x1b(ZA"), vec![532]);

    define_offset_charset_maybe_final("cr-never", 1, &[33, 126], None, 700);
    builtin_declare_equiv_charset(&[
        Value::fixnum(1),
        Value::fixnum(94),
        Value::fixnum(i64::from(b'Y')),
        Value::symbol("cr-never"),
    ])
    .unwrap();
    assert_eq!(full(b"\x1b(YA"), vec![27, 40, 89, 65]);

    define_offset_charset_maybe_final("cr-late", 1, &[33, 126], None, 800);
    define_offset_charset_maybe_final("cr-late", 1, &[33, 126], Some(b'W'), 800);
    assert_eq!(full(b"\x1b(WA"), vec![27, 40, 87, 65]);
}

/// SS2 and the following graphic bytes are one character (`coding.c:3711-3726`).
/// A short read leaves the escape unconsumed.
#[test]
fn iso2022_single_shift_reads_the_graphic_in_the_same_character() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::reset_charset_registry;
    use crate::emacs_core::coding::{Iso2022Spec, IsoFlag};
    use neovm_value::intern::intern;

    let _reset = CharsetReset;
    reset_charset_registry();
    define_offset_charset(
        "cr-3d",
        3,
        &[33, 126, 33, 126, 33, 126],
        b'Y',
        0x300000,
        None,
    );
    let spec = Iso2022Spec {
        initial: [Some(intern("ascii")), None, Some(intern("cr-3d")), None],
        request: vec![],
        reg_usage: (0, 0),
        safe_charsets: None,
        full_support: true,
        flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits)
            | IsoFlag::Designation
            | IsoFlag::SingleShift,
    };
    let decode = |bytes: &[u8]| {
        decode_via_iso2022(
            bytes,
            &spec,
            &[intern("iso-2022")],
            &mut Iso2022DecodeState::default(),
            DosEolLookahead::NotRequired,
        )
    };
    let full = decode(b"\x1bN!!!");
    assert_eq!(emacs_char_codes(&full.bytes), vec![0x300000]);
    let short = decode(b"\x1bN!!");
    assert!(emacs_char_codes(&short.bytes).is_empty());
    assert_eq!(short.consumed.bytes(), 0);
    let continued = decode(b"\x1bN!!!");
    assert_eq!(emacs_char_codes(&continued.bytes), vec![0x300000]);
}

fn plist_mark(name: &'static str) -> Option<i64> {
    use crate::emacs_core::charset::builtin_charset_plist;
    use neovm_value::plist::plist_get;
    plist_get(
        builtin_charset_plist(&[Value::symbol(name)]).unwrap(),
        &Value::symbol(":mark"),
    )
    .and_then(|value| value.as_int())
}

/// Alias plists survive a snapshot: a physical name that captured another
/// charset's vector, an in-place `setcar`, and a shared slot that must not
/// be split or joined by comparing pair contents.
#[test]
fn charset_snapshot_keeps_captured_plist_slots() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{
        builtin_charset_plist, builtin_define_charset_alias, reset_charset_registry,
        restore_charset_registry, set_charset_plist_value, snapshot_charset_registry,
    };
    use neovm_value::value::eq_value;

    let _reset = CharsetReset;
    reset_charset_registry();

    define_offset_charset("cr-phys", 1, &[33, 126], b'7', 10, Some(9));
    define_offset_charset("cr-target", 1, &[33, 126], b'6', 20, Some(1));
    builtin_define_charset_alias(&[Value::symbol("cr-phys"), Value::symbol("cr-target")]).unwrap();
    define_offset_charset("cr-target", 1, &[33, 126], b'5', 30, Some(2));
    assert_eq!(plist_mark("cr-phys"), Some(1));
    assert_eq!(plist_mark("cr-target"), Some(2));

    define_offset_charset("cr-live", 1, &[33, 126], b'4', 40, Some(1));
    let live = builtin_charset_plist(&[Value::symbol("cr-live")]).unwrap();
    // (:name NAME :code-offset N :mark 1 ...) — the mark's value cell.
    let mut cell = live;
    for _ in 0..5 {
        cell = cell.cons_cdr();
    }
    cell.set_car(Value::fixnum(2));
    assert_eq!(plist_mark("cr-live"), Some(2));

    define_offset_charset("cr-shared", 1, &[33, 126], b'3', 50, Some(1));
    builtin_define_charset_alias(&[Value::symbol("cr-share-p"), Value::symbol("cr-shared")])
        .unwrap();
    builtin_define_charset_alias(&[Value::symbol("cr-share-q"), Value::symbol("cr-shared")])
        .unwrap();
    define_offset_charset("cr-shared", 1, &[33, 126], b'2', 60, Some(8));
    assert_eq!(plist_mark("cr-share-p"), Some(1));
    assert_eq!(plist_mark("cr-share-q"), Some(1));
    let shared = builtin_charset_plist(&[Value::symbol("cr-share-p")]).unwrap();
    let shared_q = builtin_charset_plist(&[Value::symbol("cr-share-q")]).unwrap();
    assert!(eq_value(&shared, &shared_q));

    define_offset_charset("cr-equal", 1, &[33, 126], b'1', 70, Some(4));
    builtin_define_charset_alias(&[Value::symbol("cr-equal-p"), Value::symbol("cr-equal")])
        .unwrap();
    define_offset_charset("cr-equal", 1, &[33, 126], b'1', 70, Some(4));
    let before = builtin_charset_plist(&[Value::symbol("cr-equal-p")]).unwrap();
    let after = builtin_charset_plist(&[Value::symbol("cr-equal")]).unwrap();
    assert!(neovm_value::value::equal_value(&before, &after, 0));
    assert!(!eq_value(&before, &after));

    let snapshot = snapshot_charset_registry();
    reset_charset_registry();
    restore_charset_registry(snapshot);

    assert_eq!(plist_mark("cr-phys"), Some(1));
    assert_eq!(plist_mark("cr-target"), Some(2));
    assert_eq!(plist_mark("cr-live"), Some(2));
    assert_eq!(plist_mark("cr-share-p"), Some(1));
    assert_eq!(plist_mark("cr-share-q"), Some(1));
    assert!(eq_value(
        &builtin_charset_plist(&[Value::symbol("cr-share-p")]).unwrap(),
        &builtin_charset_plist(&[Value::symbol("cr-share-q")]).unwrap(),
    ));
    assert!(neovm_value::value::equal_value(
        &builtin_charset_plist(&[Value::symbol("cr-equal-p")]).unwrap(),
        &builtin_charset_plist(&[Value::symbol("cr-equal")]).unwrap(),
        0,
    ));
    assert!(!eq_value(
        &builtin_charset_plist(&[Value::symbol("cr-equal-p")]).unwrap(),
        &builtin_charset_plist(&[Value::symbol("cr-equal")]).unwrap(),
    ));

    let updated = Value::list(vec![
        Value::symbol(":name"),
        Value::symbol("cr-shared"),
        Value::symbol(":mark"),
        Value::fixnum(3),
    ]);
    let pairs = neovm_value::value::list_to_vec(&updated).unwrap();
    let stored: Vec<_> = pairs
        .chunks(2)
        .map(|pair| {
            (
                pair[0]
                    .as_symbol_id(neovm_value::tagged::value::SymbolMode::Bare)
                    .unwrap(),
                pair[1],
            )
        })
        .collect();
    set_charset_plist_value(neovm_value::intern::intern("cr-share-p"), stored, updated);
    assert_eq!(plist_mark("cr-share-q"), Some(3));
    assert_eq!(plist_mark("cr-shared"), Some(8));
}

/// A plist slot nobody still names is not a GC root. A slot an alias still
/// holds is.
#[test]
fn abandoned_charset_plist_slot_is_not_a_gc_root() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::{
        builtin_define_charset_alias, collect_charset_registry_gc_roots,
        current_charset_registry_handle, reset_charset_registry,
    };

    let _reset = CharsetReset;
    reset_charset_registry();
    const ABANDONED: i64 = 0x504C_1501;
    const KEPT: i64 = 0x504C_1502;
    define_offset_charset("cr-gc", 1, &[33, 126], b'P', 1, Some(ABANDONED));
    define_offset_charset("cr-gc", 1, &[33, 126], b'Q', 2, Some(2));
    let handle = current_charset_registry_handle();
    let mut roots = Vec::new();
    collect_charset_registry_gc_roots(&handle, &mut roots);
    assert!(roots.iter().all(|value| value.as_int() != Some(ABANDONED)));

    define_offset_charset("cr-gc-keep", 1, &[33, 126], b'R', 3, Some(KEPT));
    builtin_define_charset_alias(&[Value::symbol("cr-gc-alias"), Value::symbol("cr-gc-keep")])
        .unwrap();
    define_offset_charset("cr-gc-keep", 1, &[33, 126], b'S', 4, Some(5));
    roots.clear();
    collect_charset_registry_gc_roots(&handle, &mut roots);
    assert!(roots.iter().any(|value| value.as_int() == Some(KEPT)));
}

#[test]
fn decode_eol_bytes_in_place_matches_allocating_converter() {
    use crate::emacs_core::coding::ResolvedEol;
    let cases: &[&[u8]] = &[
        b"",
        b"plain ascii without cr",
        b"\r",
        b"\n",
        b"\r\n",
        b"\r\r\n",
        b"\r\n\r\n",
        b"a\r\nb\rc\r\n\r",
        b"\ra\r\nb\r\r\nc\r",
        b"caf\xc3\xa9\r\n\xe3\x81\x82\r\n",
    ];
    for eol in [ResolvedEol::Unix, ResolvedEol::Dos, ResolvedEol::Mac] {
        for &input in cases {
            let expected = decode_eol_bytes(input, eol);
            let mut in_place = input.to_vec();
            decode_eol_bytes_in_place(&mut in_place, eol);
            assert_eq!(in_place, expected, "eol={eol:?} input={input:?}");
        }
    }
}

#[test]
fn decode_eol_bytes_and_adjust_runs_preserves_charset_runs_across_dos_and_mac() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::coding::ResolvedEol;
    use neovm_value::value::StringTextPropertyRun;

    let prop = Value::list(vec![Value::symbol("charset"), Value::symbol("iso-8859-1")]);

    // Multibyte DOS: "é\r\nb\r\n" -> "é\nb\n" (chars 0..6 -> 0..4), 2 CRs deleted.
    let mut mb_bytes = "é\r\nb\r\n".as_bytes().to_vec();
    let mut mb_runs = vec![StringTextPropertyRun {
        start: 0,
        end: 6,
        plist: prop,
    }];
    let deleted =
        decode_eol_bytes_and_adjust_runs(&mut mb_bytes, &mut mb_runs, ResolvedEol::Dos, true);
    assert_eq!(deleted, 2);
    assert_eq!(mb_bytes, "é\nb\n".as_bytes());
    assert_eq!(mb_runs.len(), 1);
    assert_eq!((mb_runs[0].start, mb_runs[0].end), (0, 4));

    // Unibyte DOS: internal UTF-8 bytes of "ééé\r\n" (8 bytes, 5 chars -> run 0..5).
    // The CR at byte offset 6 is past end=5, so the run stays 0..5 while 1 CR is deleted.
    let mut uni_bytes = "ééé\r\n".as_bytes().to_vec();
    let mut uni_runs = vec![StringTextPropertyRun {
        start: 0,
        end: 5,
        plist: prop,
    }];
    let deleted =
        decode_eol_bytes_and_adjust_runs(&mut uni_bytes, &mut uni_runs, ResolvedEol::Dos, false);
    assert_eq!(deleted, 1);
    assert_eq!(uni_bytes, "ééé\n".as_bytes());
    assert_eq!(uni_runs.len(), 1);
    assert_eq!((uni_runs[0].start, uni_runs[0].end), (0, 5));

    // Unibyte DOS where CR precedes end: "a\r\né" (5 bytes, 4 chars -> run 0..4).
    // CR at byte offset 1 < 4 shrinks the run to 0..3.
    let mut uni_early = "a\r\né".as_bytes().to_vec();
    let mut uni_early_runs = vec![StringTextPropertyRun {
        start: 0,
        end: 4,
        plist: prop,
    }];
    let deleted = decode_eol_bytes_and_adjust_runs(
        &mut uni_early,
        &mut uni_early_runs,
        ResolvedEol::Dos,
        false,
    );
    assert_eq!(deleted, 1);
    assert_eq!(uni_early, "a\né".as_bytes());
    assert_eq!(uni_early_runs.len(), 1);
    assert_eq!((uni_early_runs[0].start, uni_early_runs[0].end), (0, 3));

    // Mac EOL replaces CR in place without changing length or interval endpoints.
    let mut mac_bytes = "a\rb\r".as_bytes().to_vec();
    let mut mac_runs = vec![StringTextPropertyRun {
        start: 0,
        end: 4,
        plist: prop,
    }];
    let deleted =
        decode_eol_bytes_and_adjust_runs(&mut mac_bytes, &mut mac_runs, ResolvedEol::Mac, true);
    assert_eq!(deleted, 0);
    assert_eq!(mac_bytes, b"a\nb\n");
    assert_eq!((mac_runs[0].start, mac_runs[0].end), (0, 4));
}

#[test]
fn decode_units_dos_trailing_cr_parity_matches_gnu() {
    crate::test_utils::init_test_tracing();
    // GNU `decode_coding_charset` (`src/coding.c:5511-5521`) pairs consecutive CRs
    // via `byte_after_cr`: odd trailing CR runs leave the final CR unconsumed;
    // even trailing CR runs consume all bytes.
    let cases: &[(&[u8], usize, bool)] = &[
        (b"\r", 0, true),
        (b"\r\r", 2, false),
        (b"\r\r\r", 2, true),
        (b"a\rb\r", 3, true),
        (b"a\r\r", 3, false),
        (b"a\r\nb\r", 4, true),
        (b"a\r\nb\r\r", 6, false),
    ];
    for &(input, expected_consumed, expected_unconsumed) in cases {
        assert_eq!(
            has_unconsumed_trailing_cr_under_dos(input),
            expected_unconsumed,
            "parity helper mismatch for {input:?}"
        );
        let decoded = decode_units(input, DosEolLookahead::Required, |unit, sink| {
            let b = unit.byte()?;
            sink.push(u32::from(b), Some(intern("koi8-r")));
            Ok(())
        });
        assert_eq!(
            decoded.consumed.bytes(),
            expected_consumed,
            "decode_units consumed mismatch for {input:?}"
        );
    }
}

#[test]
fn decode_coding_string_iso_latin_1_and_9_dos_pure_ascii_mark_charset_like_gnu() {
    crate::test_utils::init_test_tracing();
    for (coding, expected_charset) in [
        ("iso-latin-1-dos", "iso-8859-1"),
        ("iso-latin-9-dos", "iso-8859-15"),
    ] {
        let src = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(
            b"a\r\nb\r\n".to_vec(),
        ));
        let out = builtin_decode_coding_string(&[src, Value::symbol(coding)])
            .expect("decode must succeed");
        let ls = out.as_lisp_string().expect("must return LispString");
        assert_eq!(ls.as_bytes(), b"a\nb\n");
        let props = get_string_text_properties_for_value(out)
            .expect("decoded string should carry charset property across DOS EOL");
        assert_eq!(props.len(), 1);
        assert_eq!((props[0].start, props[0].end), (0, 4));
        assert_eq!(
            props[0].plist,
            Value::list(vec![
                Value::symbol("charset"),
                Value::symbol(expected_charset),
            ])
        );
    }
}

/// Neomacs safety invariant (deliberate divergence from GNU Emacs 31.1
/// `src/coding.c:2641-2650`, where re-encoding an unencodable non-ASCII
/// `default_char` leaves `charset == NULL` and dereferences
/// `CHARSET_DIMENSION(NULL)`): `encode_via_emacs_mule` falls back to ASCII
/// space instead of crashing.
#[test]
fn encode_via_emacs_mule_unencodable_non_ascii_default_char_falls_back_safely() {
    crate::test_utils::init_test_tracing();
    let source = neovm_value::heap_types::LispString::from_utf8("a\u{1F600}b");
    let unencodable_dc = Some(0x1F600);
    assert_eq!(
        encode_via_emacs_mule_legacy(&source, 0x1F600),
        b"a b".to_vec()
    );
    assert_eq!(
        encode_via_emacs_mule_prepared_with_default(&source, 0x1F600),
        b"a b".to_vec()
    );
    assert_eq!(
        encode_via_emacs_mule(&source, unencodable_dc),
        b"a b".to_vec()
    );
}

#[test]
fn multibyte_decode_segmenter_distinguishes_raw_byte8_from_literal_chars() {
    use neovm_value::emacs_char;
    use neovm_value::heap_types::LispString;

    assert!(!lisp_string_has_literal_multibyte_chars(
        &LispString::from_unibyte(vec![0xc3, 0xa9])
    ));
    assert!(!lisp_string_has_literal_multibyte_chars(
        &LispString::from_utf8("ascii")
    ));

    // Pure raw byte8 in multibyte storage has no literal multibyte chars.
    let mut byte8_only = Vec::new();
    let mut buf = [0u8; emacs_char::MAX_MULTIBYTE_LENGTH];
    for b in [0xc3u8, 0xa9u8] {
        let n = emacs_char::char_string(emacs_char::unibyte_to_char(b), &mut buf);
        byte8_only.extend_from_slice(&buf[..n]);
    }
    assert!(!lisp_string_has_literal_multibyte_chars(
        &LispString::from_emacs_bytes(byte8_only)
    ));

    // Mixed: 'a', raw byte #xe9, literal U+3042, raw byte #xf1.
    let mut mixed = vec![b'a'];
    let n = emacs_char::char_string(emacs_char::unibyte_to_char(0xe9), &mut buf);
    mixed.extend_from_slice(&buf[..n]);
    let lit_start = mixed.len();
    mixed.extend_from_slice("あ".as_bytes());
    let lit_end = mixed.len();
    let n = emacs_char::char_string(emacs_char::unibyte_to_char(0xf1), &mut buf);
    mixed.extend_from_slice(&buf[..n]);

    let s = LispString::from_emacs_bytes(mixed.clone());
    assert!(lisp_string_has_literal_multibyte_chars(&s));
    let segs = split_multibyte_decode_segments(&s);
    assert_eq!(
        segs,
        vec![
            MultibyteDecodeSegment::RawBytes(vec![b'a', 0xe9]),
            MultibyteDecodeSegment::LiteralMultibyte(&mixed[lit_start..lit_end]),
            MultibyteDecodeSegment::RawBytes(vec![0xf1]),
        ]
    );
    assert_eq!(
        multibyte_detection_bytes(&segs),
        vec![b'a', 0xe9, b' ', 0xf1]
    );

    let pure_lit = LispString::from_utf8("é\r\n");
    let pure_segs = split_multibyte_decode_segments(&pure_lit);
    assert_eq!(
        multibyte_detection_bytes(&pure_segs),
        vec![0xc3, 0xa9, b'\r', b'\n']
    );
}

#[test]
fn iso2022_preserves_ctext_extended_segments_as_raw_bytes() {
    crate::test_utils::init_test_tracing();
    let _reset = CharsetReset;
    crate::emacs_core::charset::reset_charset_registry();
    define_test_latin_charset();
    let spec = crate::emacs_core::coding::Iso2022Spec {
        initial: [
            Some(intern("ascii")),
            Some(intern("latin-iso8859-1")),
            None,
            None,
        ],
        reg_usage: (0, 1),
        request: Vec::new(),
        flags: enumflags2::BitFlags::empty(),
        full_support: true,
        safe_charsets: None,
    };
    let mut state = Iso2022DecodeState::default();
    let input = [0x1b, b'%', b'G', 0xc3, 0xa9, 0x1b, b'%', b'@'];
    let decoded = decode_via_iso2022(&input, &spec, &[], &mut state, DosEolLookahead::NotRequired);
    let mut chars = Vec::new();
    let mut pos = 0usize;
    while pos < decoded.bytes.len() {
        let (ch, len) = neovm_value::emacs_char::string_char(&decoded.bytes[pos..]);
        chars.push(ch.code());
        pos += len;
    }
    assert_eq!(
        chars,
        vec![
            0x1b,
            u32::from(b'%'),
            u32::from(b'G'),
            neovm_value::emacs_char::unibyte_to_char(0xc3),
            neovm_value::emacs_char::unibyte_to_char(0xa9),
            0x1b,
            u32::from(b'%'),
            u32::from(b'@'),
        ]
    );
    assert!(!state.embedded_utf8);
}

#[cfg(test)]
#[path = "gdh_utf8_unibyte.rs"]
mod gdh_utf8_unibyte;

#[test]
fn coding_system_family_maps_aliases_to_typed_families() {
    crate::test_utils::init_test_tracing();
    use crate::encoding::CodingFamily;

    assert_eq!(coding_system_family("big5"), CodingFamily::ChineseBig5);
    assert_eq!(coding_system_family("cp950-dos"), CodingFamily::ChineseBig5);
    assert_eq!(
        coding_system_family("big5-hkscs-mac"),
        CodingFamily::ChineseBig5Hkscs
    );
    assert_eq!(coding_system_family("gb2312"), CodingFamily::ChineseIso8bit);
    assert_eq!(coding_system_family("us-ascii"), CodingFamily::Ascii);
    assert_eq!(coding_system_family("iso-8859-1"), CodingFamily::IsoLatin1);
    assert_eq!(
        coding_system_family("latin-9-unix"),
        CodingFamily::IsoLatin9
    );
    assert_eq!(
        coding_system_family("emacs-internal"),
        CodingFamily::Utf8Emacs
    );
    assert_eq!(
        coding_system_family("utf-16be-with-signature"),
        CodingFamily::Utf16Be
    );
    assert_eq!(coding_system_family("utf-16le-unix"), CodingFamily::Utf16Le);
    assert_eq!(coding_system_family("utf-16"), CodingFamily::Utf16);
    assert_eq!(coding_system_family("unix"), CodingFamily::Undecided);
    assert_eq!(coding_system_family("user-defined"), CodingFamily::Other);
}

#[test]
fn pure_filename_utf7_and_hz_encoders_match_lisp_hooks() {
    crate::test_utils::init_test_tracing();
    use neovm_value::heap_types::LispString;

    // UTF-7 byte8 (4194176 = 0x3FFF80) maps to default space (0x0020 -> +ACA),
    // and surrogate 0xD800 emits raw UTF-16 unit 0xD800 (+2AA), matching
    // `utf-7-encode` (`lisp/international/utf-7.el`).
    let mut byte8_buf = Vec::new();
    let mut tmp = [0u8; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
    let len = neovm_value::emacs_char::char_string(4194176, &mut tmp);
    byte8_buf.extend_from_slice(&tmp[..len]);
    let byte8 = LispString::from_emacs_bytes(byte8_buf);
    assert_eq!(encode_via_utf7(&byte8, false), b"+ACA");
    assert_eq!(encode_via_utf7(&byte8, true), b"&ACA-");

    let mut surr_buf = Vec::new();
    let len = neovm_value::emacs_char::char_string(0xD800, &mut tmp);
    surr_buf.extend_from_slice(&tmp[..len]);
    let surr = LispString::from_emacs_bytes(surr_buf);
    assert_eq!(encode_via_utf7(&surr, false), b"+2AA");
    assert_eq!(encode_via_utf7(&surr, true), b"&2AA-");

    // Long shifted runs match `utf-7-encode` (`lisp/international/utf-7.el:104-112`):
    // 28 CJK chars -> 75 Base64 chars (under 76); 30 CJK chars -> truncated at 76.
    let s28 = LispString::from_utf8(&format!("{}.png", "中".repeat(28)));
    let encoded_28 = encode_via_utf7(&s28, false);
    assert_eq!(encoded_28.len(), 81);
    assert!(encoded_28.starts_with(b"+Ti1O") && encoded_28.ends_with(b"Ti0-.png"));

    let s30 = LispString::from_utf8(&format!("{}.png", "中".repeat(30)));
    let encoded_30 = encode_via_utf7(&s30, false);
    assert_eq!(encoded_30.len(), 82);
    assert!(encoded_30.starts_with(b"+Ti1O") && encoded_30.ends_with(b"Ti1O-.png"));

    // HZ non-GB2312 characters emit `\uXXXX` / `\UXXXXXXXX` escapes, matching
    // `pre-write-encode-hz` (`lisp/language/china-util.el`).
    let gb2312 = neovm_value::intern::intern("chinese-gb2312");
    let emoji = LispString::from_utf8("a\u{1F600}b");
    assert_eq!(encode_via_hz(&emoji, gb2312, None), b"a\\U0001F600b");
    let bmp_non_gb = LispString::from_utf8("\u{0100}");
    assert_eq!(encode_via_hz(&bmp_non_gb, gb2312, None), b"\\u0100");
}

#[test]
fn utf16_signature_is_only_consumed_once_across_stream_chunks() {
    crate::test_utils::init_test_tracing();
    let mut state = Utf16DecodeState::default();
    let first = decode_via_utf16(
        &[0xFE, 0xFF, 0xD8, 0x00],
        Utf16Endian::Big,
        Utf16Bom::Declared,
        &mut state,
        DosEolLookahead::NotRequired,
    );
    assert!(emacs_char_codes(&first.bytes).is_empty());
    assert!(state.bom_consumed);
    assert_eq!(state.surrogate, Some(0xD800));

    let second = decode_via_utf16(
        &[0xFE, 0xFF, 0xDC, 0x00],
        Utf16Endian::Big,
        Utf16Bom::Declared,
        &mut state,
        DosEolLookahead::NotRequired,
    );
    assert_eq!(
        emacs_char_codes(&second.bytes),
        vec![0xD8, 0x00, 0xFEFF, 0x10000]
    );
    assert_eq!(state.surrogate, None);
}

#[test]
fn iso2022_encode_respects_charset_text_property_and_dos_eol() {
    crate::test_utils::init_test_tracing();
    use crate::emacs_core::charset::reset_charset_registry;
    use crate::emacs_core::coding::{Iso2022Spec, IsoFlag, PreferredCharsetRuns};
    use neovm_value::heap_types::LispString;
    use neovm_value::intern::intern;
    use neovm_value::tagged::SymbolMode;
    use neovm_value::value::positions::{CharPos0, CharRange};
    use neovm_value::value::text_props::TextPropertyTable;

    let _reset = CharsetReset;
    reset_charset_registry();
    // Define two overlapping ISO-2022 charsets covering U+00E9 (233):
    // `pref-first` (higher default priority, ESC , A) and `pref-second`
    // (lower default priority, ESC $ A, selected only via `charset` property).
    define_offset_charset("pref-first", 1, &[32, 127], b'A', 160, None);
    define_offset_charset("pref-second", 1, &[33, 126], b'Z', 160, None);
    let pref_second = intern("pref-second");
    let spec = Iso2022Spec {
        initial: [Some(intern("ascii")), None, None, None],
        request: vec![],
        reg_usage: (0, 0),
        safe_charsets: None,
        full_support: true,
        flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits)
            | IsoFlag::Designation
            | IsoFlag::AsciiAtEol
            | IsoFlag::AsciiAtCntl,
    };

    // Propertize `a\né\nb` with `(charset pref-second)` and verify DOS EOL
    // remapping preserves the preferred charset on `é` (index 2 -> 3).
    let mut table = TextPropertyTable::new();
    table.put_property_in_char_range(
        CharRange::new(CharPos0::new(0), CharPos0::new(5)),
        Value::symbol("charset"),
        Value::from_sym_id(pref_second),
    );
    let source = LispString::from_utf8("a\n\u{00E9}\nb").with_text_properties(table);
    let runs = PreferredCharsetRuns::from_source(&source, SymbolMode::Bare);
    assert!(!runs.is_empty());

    let expanded =
        expand_source_eol_policy(&source, crate::emacs_core::coding::ResolvedEol::Dos).unwrap();
    let remapped = runs.remap_dos_eol(&source);
    let mut state = CodingEncoderState::default();
    let bytes = encode_via_iso2022_with_default(
        &expanded,
        &spec,
        &[intern("iso-2022")],
        EncodingBoundary::CompleteText,
        &mut state,
        None,
        &remapped,
    );
    // `define_offset_charset` maps `pref-second` (min 33, offset 160) so U+00E9
    // encodes as `(233 - 160) + 33 = 106 ('j')` under ESC ( Z, whereas the
    // default `pref-first` (min 32, offset 160) encodes as `105 ('i')` under ESC , A.
    assert_eq!(bytes, b"a\r\n\x1b(Zj\x1b(B\r\nb");

    // Without `IsoFlag::Designation`, the `charset` text property is ignored
    // (GNU `src/coding.c:5750-5751`).
    let no_desig_spec = Iso2022Spec {
        flags: enumflags2::BitFlags::from_flag(IsoFlag::SevenBits)
            | IsoFlag::AsciiAtEol
            | IsoFlag::AsciiAtCntl,
        ..spec
    };
    let mut state_no_desig = CodingEncoderState::default();
    let bytes_no_desig = encode_via_iso2022_with_default(
        &expanded,
        &no_desig_spec,
        &[intern("iso-2022")],
        EncodingBoundary::CompleteText,
        &mut state_no_desig,
        None,
        &remapped,
    );
    assert_eq!(bytes_no_desig, b"a\r\n\x1b,Ai\x1b(B\r\nb");
}
