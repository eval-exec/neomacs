use super::*;

fn names(list: &[FontFamilyName]) -> Vec<&str> {
    list.iter().map(FontFamilyName::as_str).collect()
}

fn family(name: &str) -> FontFamilyName {
    FontFamilyName::new(name.to_string()).expect("family name")
}

#[test]
fn an_x11_frame_lists_fontconfig_then_x_core_then_fontconfig_again() {
    let composed =
        compose_frame_family_list(LinuxFrameDisplay::X11.driver_order(), |enumeration| {
            match enumeration {
                LinuxFamilyEnumeration::Fontconfig => {
                    vec![family("Noto Sans"), family("Noto Sans")]
                }
                LinuxFamilyEnumeration::XCore => vec![family("fixed")],
            }
        });
    assert_eq!(
        names(&composed),
        ["Noto Sans", "Noto Sans", "fixed", "Noto Sans", "Noto Sans"]
    );
}

#[test]
fn a_wayland_frame_has_no_x_core_driver() {
    let mut asked = Vec::new();
    let composed =
        compose_frame_family_list(LinuxFrameDisplay::Wayland.driver_order(), |enumeration| {
            asked.push(enumeration);
            vec![family("Noto Sans")]
        });
    assert_eq!(names(&composed), ["Noto Sans", "Noto Sans"]);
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
    assert_eq!(
        names(&families),
        ["fixed", "courier", "fixed", "lucida\u{e9}"]
    );
}
