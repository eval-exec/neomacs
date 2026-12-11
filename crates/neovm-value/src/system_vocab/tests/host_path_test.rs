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
fn rootless_verbatim_drive_stays_verbatim() {
    // `\\?\C:` is not `C:`. Bare `C:` means the process cwd on that drive.
    assert_eq!(simplify_windows_verbatim_units(&wide(r"\\?\C:")), None);
    assert_eq!(simplify_windows_verbatim_units(&wide(r"\\?\d:")), None);
}

#[test]
fn component_longer_than_255_utf16_units_stays_verbatim() {
    // `C:\` + 256 units is 259, under MAX_PATH (260). The component rule is
    // what rejects it. 255 units still simplifies.
    let over = format!(r"\\?\C:\{}", "a".repeat(256));
    assert_eq!(simplify_windows_verbatim_units(&wide(&over)), None);

    let ok = format!(r"\\?\C:\{}", "a".repeat(255));
    let simplified =
        simplify_windows_verbatim_units(&wide(&ok)).expect("255-unit component simplifies");
    assert_eq!(from_wide(&simplified), format!(r"C:\{}", "a".repeat(255)));
}

#[test]
fn max_path_boundary_uses_short_components() {
    // 255-unit components must not be what rejects these. The stripped drive
    // path is `C:\` plus the body. 259 units simplifies; 260 stays verbatim.
    let drive_259 = format!(r"\\?\C:\{}a", r"ab\".repeat(85));
    assert_eq!(wide(&drive_259).len(), 4 + 259, "drive input length");
    let simplified = simplify_windows_verbatim_units(&wide(&drive_259))
        .expect("259-unit stripped drive path simplifies");
    assert_eq!(simplified.len(), 259);

    let drive_260 = format!(r"\\?\C:\{}ab", r"ab\".repeat(85));
    assert_eq!(wide(&drive_260).len(), 4 + 260, "drive input length");
    assert_eq!(simplify_windows_verbatim_units(&wide(&drive_260)), None);

    // Stripped UNC is `\\` + `server\share\` + body. 259 simplifies; 260 does not.
    let unc_body = format!(r"server\share\{}a", r"ab\".repeat(81));
    let unc_259 = format!(r"\\?\UNC\{unc_body}");
    let unc_simplified = simplify_windows_verbatim_units(&wide(&unc_259))
        .expect("259-unit stripped UNC path simplifies");
    assert_eq!(unc_simplified.len(), 259);

    let unc_260 = format!(r"\\?\UNC\server\share\{}ab", r"ab\".repeat(81));
    assert_eq!(simplify_windows_verbatim_units(&wide(&unc_260)), None);
}

#[test]
fn unc_without_a_share_stays_verbatim() {
    assert_eq!(
        simplify_windows_verbatim_units(&wide(r"\\?\UNC\server")),
        None
    );
    assert_eq!(
        simplify_windows_verbatim_units(&wide(r"\\?\UNC\server\")),
        None
    );
    assert_eq!(simplify_windows_verbatim_units(&wide(r"\\?\UNC\.\x")), None);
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
