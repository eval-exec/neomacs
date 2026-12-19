use super::*;

#[test]
fn an_x11_frame_lists_fontconfig_then_x_core_then_fontconfig_again() {
    let composed =
        compose_frame_family_list(LinuxFrameDisplay::X11.driver_order(), |enumeration| {
            match enumeration {
                LinuxFamilyEnumeration::Fontconfig => {
                    vec!["Noto Sans", "Noto Sans"]
                }
                LinuxFamilyEnumeration::XCore => vec!["fixed"],
            }
        });
    assert_eq!(
        composed,
        ["Noto Sans", "Noto Sans", "fixed", "Noto Sans", "Noto Sans"]
    );
}

#[test]
fn a_wayland_frame_has_no_x_core_driver() {
    let mut asked = Vec::new();
    let composed =
        compose_frame_family_list(LinuxFrameDisplay::Wayland.driver_order(), |enumeration| {
            asked.push(enumeration);
            vec!["Noto Sans"]
        });
    assert_eq!(composed, ["Noto Sans", "Noto Sans"]);
    assert!(!asked.contains(&LinuxFamilyEnumeration::XCore));
}

#[test]
fn x_core_families_skip_consecutive_repeats_and_malformed_names() {
    let server_names: [&[u8]; 7] = [
        b"-misc-fixed-medium-r-normal--13-120-75-75-c-70-iso8859-1",
        b"-misc-fixed-bold-r-normal--13-120-75-75-c-70-iso8859-1",
        b"-adobe-courier-medium-r-normal--12-120-75-75-m-70-iso8859-1",
        b"-misc-fixed-medium-r-normal--20-200-75-75-c-100-iso8859-1",
        b"cursor",
        // An empty family field.
        b"-misc--medium-r-normal--0-0-0-0-p-0-iso8859-1",
        b"-b&h-lucida\xe9-medium-r-normal--10-100-75-75-p-58-iso8859-1",
    ];
    let families = x_core_families_from_names(server_names);
    let families: Vec<&[u8]> = families.iter().map(|family| family.0.as_slice()).collect();
    // GNU interns the raw bytes for the decoded length, so the Latin-1
    // family reads one byte past its field (`src/xfont.c:638-639`).
    assert_eq!(
        families,
        [&b"fixed"[..], b"courier", b"fixed", b"lucida\xe9-"]
    );
}

#[test]
fn x_core_families_keep_spaces_in_the_family_field() {
    let families = x_core_families_from_names([
        &b"-misc-fixed -medium-r-normal--13-120-75-75-c-70-iso8859-1"[..],
    ]);
    assert_eq!(families, [XCoreFamilyBytes(b"fixed ".to_vec())]);
}
