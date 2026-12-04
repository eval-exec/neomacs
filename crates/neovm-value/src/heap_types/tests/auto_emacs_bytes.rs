use super::{LispString, StringCharacterCountKind};
use crate::emacs_char::{EmacsChar, MAX_MULTIBYTE_LENGTH, char_string};

#[test]
fn auto_emacs_bytes_classifies_the_entire_payload_like_gnu_make_string() {
    let mut rows = vec![
        (vec![], false, 0),
        (b"abc".to_vec(), false, 3),
        (b"a\0b".to_vec(), false, 3),
        ("é".as_bytes().to_vec(), true, 1),
        (vec![0xc0, 0x80], false, 2),
        (vec![0xc1, 0xbf], false, 2),
        (vec![0xc3, 0xa9, 0xc0, 0x80], false, 4),
        (vec![0x80, 0xc3, 0xa9], false, 3),
    ];
    for code in [0xd800, 0xdfff, 0x110000, 0x3fff7f] {
        let mut bytes = [0; MAX_MULTIBYTE_LENGTH];
        let n = EmacsChar::from_code(code).unwrap().char_string(&mut bytes);
        rows.push((bytes[..n].to_vec(), true, 1));
    }
    for (bytes, multibyte, chars) in rows {
        let string = LispString::from_auto_emacs_bytes(bytes.clone());
        assert_eq!(string.as_bytes(), bytes);
        assert_eq!(string.is_multibyte(), multibyte, "{bytes:?}");
        assert_eq!(string.schars(), chars, "{bytes:?}");
        assert_eq!(
            string.character_count_kind(),
            StringCharacterCountKind::Computed
        );
    }
}
