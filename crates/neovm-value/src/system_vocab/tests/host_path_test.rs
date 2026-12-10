use super::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn from_wide(units: &[u16]) -> String {
    String::from_utf16(units).expect("valid UTF-16")
}

#[test]
fn simplifies_safe_drive_and_unc_verbatim_paths() {
    let drive = simplify_windows_verbatim_units(&wide(r"\\?\C:\Users\eval\neomacs\etc"))
        .expect("safe drive path simplifies");
    assert_eq!(from_wide(&drive), r"C:\Users\eval\neomacs\etc");

    let unc = simplify_windows_verbatim_units(&wide(r"\\?\UNC\server\share\neomacs\etc"))
        .expect("safe UNC path simplifies");
    assert_eq!(from_wide(&unc), r"\\server\share\neomacs\etc");

    // Trailing slash on directory paths is safe.
    let dir = simplify_windows_verbatim_units(&wide(r"\\?\D:\work\bin\"))
        .expect("trailing backslash simplifies");
    assert_eq!(from_wide(&dir), r"D:\work\bin\");
}

#[test]
fn preserves_verbatim_when_plain_win32_path_would_change_meaning() {
    // Volume GUID and GLOBALROOT are not drive/UNC paths.
    assert_eq!(
        simplify_windows_verbatim_units(&wide(r"\\?\Volume{01234567-89ab}\foo")),
        None
    );
    assert_eq!(
        simplify_windows_verbatim_units(&wide(r"\\?\GLOBALROOT\Device\HarddiskVolume1")),
        None
    );

    // >= MAX_PATH (260 UTF-16 code units).
    let long_path = format!(r"\\?\C:\{}", "a".repeat(260));
    assert_eq!(simplify_windows_verbatim_units(&wide(&long_path)), None);

    // Trailing dot or space on a component requires verbatim prefix.
    assert_eq!(
        simplify_windows_verbatim_units(&wide(r"\\?\C:\dir\trailing.")),
        None
    );
    assert_eq!(
        simplify_windows_verbatim_units(&wide(r"\\?\C:\dir\trailing ")),
        None
    );
    assert_eq!(
        simplify_windows_verbatim_units(&wide(r"\\?\C:\dir.\file.txt")),
        None
    );

    // Reserved Win32 device names (with or without extension, case-insensitive).
    for reserved in [
        r"\\?\C:\dir\CON",
        r"\\?\C:\dir\nul.txt",
        r"\\?\C:\dir\Com1.log",
        r"\\?\C:\dir\lpt9",
        r"\\?\C:\dir\AUX .txt",
    ] {
        assert_eq!(
            simplify_windows_verbatim_units(&wide(reserved)),
            None,
            "reserved device name {reserved} must stay verbatim"
        );
    }

    // Non-reserved names sharing a prefix still simplify.
    let ok = simplify_windows_verbatim_units(&wide(r"\\?\C:\dir\console.rs"))
        .expect("console.rs is not reserved");
    assert_eq!(from_wide(&ok), r"C:\dir\console.rs");
}

#[test]
fn preserves_unpaired_wtf8_surrogates_losslessly() {
    let mut input = wide(r"\\?\C:\dir\");
    input.push(0xD800); // lone high surrogate
    input.extend(wide(".el"));
    let simplified =
        simplify_windows_verbatim_units(&input).expect("lone surrogate should pass through");
    let mut expected = wide(r"C:\dir\");
    expected.push(0xD800);
    expected.extend(wide(".el"));
    assert_eq!(simplified, expected);
}
