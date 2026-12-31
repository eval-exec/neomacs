use super::*;

fn shape(string: LispString) -> (bool, Vec<u8>) {
    (string.is_multibyte(), string.as_bytes().to_vec())
}

#[test]
fn unibyte_keeps_every_byte() {
    for bytes in [&b"plain"[..], b"a\x80\xffb", "é漢".as_bytes(), b""] {
        assert_eq!(
            shape(ForeignBytes::from(bytes.to_vec()).into_unibyte()),
            (false, bytes.to_vec())
        );
    }
}

#[test]
fn a_system_message_is_multibyte_unless_it_is_not_utf_8() {
    let message = |text: &[u8]| shape(ForeignBytes::from(text.to_vec()).into_system_message());
    assert_eq!(message(b"Bad"), (true, b"Bad".to_vec()));
    assert_eq!(message("é".as_bytes()), (true, "é".as_bytes().to_vec()));
    assert_eq!(message(b"\xe9"), (false, b"\xe9".to_vec()));
}

#[test]
fn by_content_is_multibyte_only_for_valid_non_ascii_text() {
    for (bytes, multibyte) in [
        (&b"plain"[..], false),
        ("é漢".as_bytes(), true),
        (b"\xc3\xa9 \xff", false),
        (b"\xe9", false),
    ] {
        assert_eq!(
            shape(ForeignBytes::from(bytes.to_vec()).into_string_by_content()),
            (multibyte, bytes.to_vec())
        );
    }
}

#[test]
fn a_c_string_and_a_directory_name() {
    assert_eq!(
        ForeignBytes::from_c_str(c"\xff"),
        ForeignBytes::from(vec![0xff])
    );
    assert_eq!(ForeignBytes::from("/a").as_directory(), "/a/");
    assert_eq!(ForeignBytes::from("/a/").as_directory(), "/a/");
}

#[cfg(unix)]
#[test]
fn an_operating_system_string_keeps_its_bytes() {
    use std::os::unix::ffi::OsStrExt;
    let name = OsStr::from_bytes(b"/p\xff\xc3\xa9");
    assert_eq!(ForeignBytes::from_os_str(name).as_bytes(), name.as_bytes());
    assert_eq!(
        ForeignBytes::from_host_path(Path::new(name)).as_bytes(),
        name.as_bytes()
    );
}

#[cfg(windows)]
#[test]
fn an_unpaired_surrogate_is_a_character() {
    use std::os::windows::ffi::OsStringExt;
    let name = std::ffi::OsString::from_wide(&[0x61, 0xd800, 0xe9]);
    let string = ForeignBytes::from_os_str(&name).into_string_by_content();
    assert!(string.is_multibyte());
    assert_eq!(string.schars(), 3);
}
