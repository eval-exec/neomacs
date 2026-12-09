use super::*;

/// The values GNU reports for these names on a graphic frame (`(color-values
/// NAME)`), i.e. `etc/rgb.txt` itself. The left column is the issue #545
/// report's color list.
#[test]
fn database_names_answer_the_gnu_rgb_txt_values() {
    for (name, expected) in [
        ("gray14", (36, 36, 36)),
        ("gray50", (127, 127, 127)),
        ("gray75", (191, 191, 191)),
        ("green", (0, 255, 0)),
        ("maroon", (176, 48, 96)),
        ("purple", (160, 32, 240)),
        ("gray", (190, 190, 190)),
        ("light blue", (173, 216, 230)),
    ] {
        assert_eq!(x11_color_lookup(name), Some(expected), "{name}");
    }
}

/// XParseColor and the W32 map both match names case-insensitively
/// (`lstrcmpi`, `src/w32fns.c:867`).
#[test]
fn database_names_match_case_insensitively() {
    assert_eq!(x11_color_lookup("GRAY14"), Some((36, 36, 36)));
    assert_eq!(x11_color_lookup("Light Blue"), Some((173, 216, 230)));
}

/// The names the X11R6 database GNU ships does not define stay unresolved, so
/// the caller can apply GNU's fallback instead of inventing a color. `aqua` is
/// a CSS/SVG addition that `etc/rgb.txt` never contained.
#[test]
fn names_absent_from_the_database_resolve_to_nothing() {
    assert_eq!(x11_color_lookup("aqua"), None);
    assert_eq!(x11_color_lookup("no-such-color"), None);
    // XPM's transparency keyword is not a database name: GNU checks it before
    // consulting the color hook at all (`src/image.c:6505`).
    assert_eq!(x11_color_lookup("none"), None);
}

/// GNU scales channel values instead of zero-extending them (`#f00` is
/// `#ff0000`, src/xterm.c:9276-9280) and accepts 1..=4 digits per channel
/// (`parse_color_spec`, src/xfaces.c:984-1017).
#[test]
fn hex_forms_scale_every_channel_width() {
    for (spec, expected) in [
        ("#f00", (255, 0, 0)),
        ("#abc", (170, 187, 204)),
        ("#aabbcc", (170, 187, 204)),
        ("#fff000000", (255, 0, 0)),
        ("#000fff000", (0, 255, 0)),
        ("#ffff00000000", (255, 0, 0)),
        ("#ffffffffffff", (255, 255, 255)),
        ("#F0F0F0", (240, 240, 240)),
    ] {
        assert_eq!(x11_hex_color(spec), Some(expected), "{spec}");
    }
}

/// The numeric forms of GNU `parse_color_spec` -- the `#` widths and the
/// `rgb:`/`rgbi:` arms -- in the 16-bit channels the evaluator's `color-values`
/// reports, which is where neomacs's `color-values-from-color-spec` pins them
/// through the builtin.
#[test]
fn numeric_specs_answer_gnu_sixteen_bit_channels() {
    assert_eq!(x11_color_spec_16bit(b"#fff"), Some((65535, 65535, 65535)));
    assert_eq!(x11_color_spec_16bit(b"#f00"), Some((65535, 0, 0)));
    assert_eq!(x11_color_spec_16bit(b"#abc"), Some((43690, 48059, 52428)));
    assert_eq!(x11_color_spec_16bit(b"rgb:f/0/0"), Some((65535, 0, 0)));
    assert_eq!(
        x11_color_spec_16bit(b"rgb:abc/def/012"),
        Some((43978, 57085, 288))
    );
    assert_eq!(x11_color_spec_16bit(b"rgbi:1/0/0"), Some((65535, 0, 0)));
    assert_eq!(x11_color_spec_16bit(b"rgbi:0.5/0/0"), Some((32768, 0, 0)));
    // Rejected forms, as GNU rejects them.
    assert_eq!(x11_color_spec_16bit(b"#abcd"), None);
    assert_eq!(x11_color_spec_16bit(b"rgb:ff/00"), None);
    // The UTF-8 bytes of a non-ASCII character, which GNU's byte walk rejects.
    assert_eq!(x11_color_spec_16bit(b"rgb:\xe3\x81\x82/0/0"), None);
    assert_eq!(x11_color_spec_16bit(b"rgbi:2/0/0"), None);
    assert_eq!(x11_color_spec_16bit(b"red"), None);
}

/// Malformed hex resolves to nothing rather than to black, and a multi-byte
/// character is rejected as the non-hex byte GNU sees, not sliced.
#[test]
fn malformed_hex_resolves_to_nothing() {
    assert_eq!(x11_hex_color("#"), None);
    assert_eq!(x11_hex_color("#abcd"), None);
    assert_eq!(x11_hex_color("#fffffffffffff"), None);
    assert_eq!(x11_hex_color("#xyz"), None);
    assert_eq!(x11_hex_color("#ééé"), None);
    assert_eq!(x11_hex_color("ff0000"), None);
}

#[test]
fn values_resolve_as_hex_or_name() {
    assert_eq!(x11_color_value("#00ff00"), Some((0, 255, 0)));
    assert_eq!(x11_color_value("light blue"), Some((173, 216, 230)));
    assert_eq!(x11_color_value("aqua"), None);
}

/// The compiled table must be `etc/rgb.txt`, entry for entry: a build script
/// that dropped or mangled lines would otherwise resolve names to nothing and
/// paint them with the fallback, which is the bug this table prevents.
#[test]
fn compiled_table_matches_every_rgb_txt_entry() {
    let path = neomacs_infra::workspace_root().join("etc/rgb.txt");
    let content = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    let mut entries = 0;
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let expected = (
            parts.next().and_then(|s| s.parse::<u8>().ok()),
            parts.next().and_then(|s| s.parse::<u8>().ok()),
            parts.next().and_then(|s| s.parse::<u8>().ok()),
        );
        let name = parts.collect::<Vec<_>>().join(" ");
        let (Some(red), Some(green), Some(blue)) = expected else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        entries += 1;
        assert_eq!(
            x11_color_lookup(&name),
            Some((red, green, blue)),
            "{name} from {}",
            path.display()
        );
        let collapsed = name.replace(' ', "");
        assert_eq!(
            x11_color_lookup(&collapsed),
            Some((red, green, blue)),
            "collapsed spelling of {name}"
        );
    }
    assert!(
        entries > 700,
        "parsed only {entries} entries from {}",
        path.display()
    );
    assert_eq!(X11_COLOR_ENTRIES.len(), entries);
}

#[test]
fn platform_color_map_resolves_x11_ns_and_win32_policies_matching_gnu_contracts() {
    let x11 = PlatformColorMap::empty();
    // X11 (Linux `x_parse_color` / `XParseColor` / Xcms): no whitespace trimming,
    // case-insensitive `rgb:` and `rgbi:` prefixes, full 16-bit numeric precision,
    // no decimal triples, no trailing-digit approximation.
    assert_eq!(x11.policy(), ColorResolutionPolicy::X11);
    assert_eq!(x11.resolve_16bit("rgb:ff/00/00"), Some((65535, 0, 0)));
    assert_eq!(x11.resolve_16bit("RGB:ff/00/00"), Some((65535, 0, 0)));
    assert_eq!(x11.resolve_16bit("rgbi:1/0/0"), Some((65535, 0, 0)));
    assert_eq!(
        x11.resolve_16bit("rgbi:0.5/0.25/0"),
        Some((32768, 16384, 0))
    );
    // Non-lowercase `RGBI:` / `Rgbi:` hit libX11-1.8.13 `XcmsRGBiToRGB`
    // (`src/xcms/LRGB.c:225-414, 1103-1226, 1642-1714`) with the default
    // Tektronix CRT LUT and `MASK[8] = 0xff00`.
    assert_eq!(x11.resolve_16bit("RGBI:1/0/0"), Some((65280, 0, 0)));
    assert_eq!(x11.resolve_16bit("Rgbi:0/1/0"), Some((0, 65280, 0)));
    assert_eq!(
        x11.resolve_16bit("RGBI:0.5/0.25/0"),
        Some((49408, 36096, 0))
    );
    assert_eq!(
        x11.resolve_16bit("Rgbi:0.25/0.5/0.75"),
        Some((37632, 47872, 57088))
    );
    assert_eq!(
        x11.resolve_16bit("RGBI:0.1/0.2/0.3"),
        Some((26368, 33024, 38912))
    );
    assert_eq!(x11.resolve_16bit("RGBI:0/0/0"), Some((0, 0, 0)));
    assert_eq!(x11.resolve_16bit("RGBI:1/1/1"), Some((65280, 65280, 65280)));
    assert_eq!(x11.resolve_16bit("RGBI:0.5/0.25/0extra"), None);
    assert_eq!(
        x11.resolve_16bit("RGBI:0.5/0.25/0z"),
        Some((49408, 36096, 0))
    );
    assert_eq!(
        x11.resolve_16bit("RGBI:0,5/0,25/0"),
        Some((49408, 36096, 0))
    );
    assert_eq!(x11.resolve_16bit("Red"), Some((65535, 0, 0)));
    assert_eq!(x11.resolve_16bit(" red"), None);
    assert_eq!(x11.resolve_16bit("red "), None);
    assert_eq!(x11.resolve_16bit("#000100020003"), Some((1, 2, 3)));
    assert_eq!(x11.resolve_16bit("#fff"), Some((65535, 65535, 65535)));
    assert_eq!(x11.resolve_16bit(""), None);
    assert_eq!(x11.resolve_16bit("Grey50"), Some((32639, 32639, 32639)));
    assert_eq!(x11.resolve_16bit("light blue"), Some((44461, 55512, 59110)));
    assert_eq!(x11.resolve_16bit("LightBlue"), Some((44461, 55512, 59110)));
    assert_eq!(x11.resolve_16bit("1 0 0"), None);
    assert_eq!(x11.resolve_16bit(".5 .5 .5"), None);
    assert_eq!(x11.resolve_16bit("red7"), None);

    // Ns (macOS `ns_get_color`, `src/nsterm.m:2191-2297`): strict lowercase
    // `parse_color_spec` prefixes, decimal `[0, 1]` triples starting with
    // `'0' | '1' | '.'`, and `etc/rgb.txt` fallback.
    let ns = PlatformColorMap::ns();
    assert_eq!(ns.policy(), ColorResolutionPolicy::Ns);
    assert_eq!(ns.resolve_16bit("rgb:ff/00/00"), Some((65535, 0, 0)));
    assert_eq!(ns.resolve_16bit("RGB:ff/00/00"), None);
    assert_eq!(ns.resolve_16bit("rgbi:1/0/0"), Some((65535, 0, 0)));
    assert_eq!(ns.resolve_16bit("RGBI:1/0/0"), None);
    assert_eq!(ns.resolve_16bit("Rgbi:0/1/0"), None);
    assert_eq!(ns.resolve_16bit("#000100020003"), Some((1, 2, 3)));
    assert_eq!(ns.resolve_16bit("#fff"), Some((65535, 65535, 65535)));
    assert_eq!(ns.resolve_16bit(""), None);
    assert_eq!(ns.resolve_16bit("1 0 0"), Some((65535, 0, 0)));
    assert_eq!(ns.resolve_16bit(".5 .5 .5"), Some((32768, 32768, 32768)));
    assert_eq!(ns.resolve_16bit("0 0.5 1"), Some((0, 32768, 65535)));
    assert_eq!(ns.resolve_16bit("1 0 0 extra"), Some((65535, 0, 0)));
    assert_eq!(
        ns.resolve_16bit("0.25 0.5 0.75"),
        Some((16384, 32768, 49151))
    );
    assert_eq!(
        ns.resolve_16bit("0.5e0 0.5 0.5"),
        Some((32768, 32768, 32768))
    );
    assert_eq!(
        ns.resolve_16bit("0.5 0.5 0.5e-1"),
        Some((32768, 32768, 3277))
    );
    assert_eq!(ns.resolve_16bit("00 01 .5"), Some((0, 65535, 32768)));
    assert_eq!(ns.resolve_16bit("1. 0. 0."), Some((65535, 0, 0)));
    assert_eq!(ns.resolve_16bit("1\t0\n0"), Some((65535, 0, 0)));
    assert_eq!(ns.resolve_16bit("1 0"), None);
    assert_eq!(ns.resolve_16bit("2 0 0"), None);
    assert_eq!(ns.resolve_16bit("-0.5 0 0"), None);
    assert_eq!(ns.resolve_16bit(" 1 0 0"), None);
    assert_eq!(ns.resolve_16bit("0.5,0.5,0.5"), None);
    assert_eq!(ns.resolve_16bit(". . ."), None);
    assert_eq!(ns.resolve_16bit("0.5abc 0 0"), None);
    assert_eq!(ns.resolve_16bit("Grey50"), Some((32639, 32639, 32639)));
    assert_eq!(ns.resolve_16bit("light blue"), Some((44461, 55512, 59110)));
    assert_eq!(ns.resolve_16bit("LightBlue"), Some((44461, 55512, 59110)));
    // GNU `ns_defined_color` -> `ns_query_color` (`src/nsterm.m:2324-2326`)
    // truncates `(unsigned short)(c * 65535)`, whereas `Fxw_color_values`
    // (`src/nsfns.m:2642-2643`) rounds with `lrint`.
    assert_eq!(
        ns.resolve_defined_16bit(".5 .5 .5"),
        Some((32767, 32767, 32767))
    );
    assert_eq!(
        ns.resolve_defined_16bit("0.25 0.5 0.75"),
        Some((16383, 32767, 49151))
    );
    assert_eq!(ns.resolve_defined_16bit("0 0.5 1"), Some((0, 32767, 65535)));
    assert_eq!(
        ns.resolve_defined_16bit("rgbi:0.5/0.25/0"),
        Some((32768, 16384, 0))
    );
    let ns_list = PlatformColorMap::ns_with_entries(vec![
        NsColorEntry {
            name: "Red".into(),
            xw_rgb16: (65535, 9773, 0),
            defined_rgb16: (65535, 9773, 0),
        },
        NsColorEntry {
            name: "light blue".into(),
            xw_rgb16: (44461, 55512, 59110),
            defined_rgb16: (44460, 55511, 59109),
        },
    ]);
    assert_eq!(ns_list.resolve_16bit("Red"), Some((65535, 9773, 0)));
    assert_eq!(ns_list.resolve_defined_16bit("red"), Some((65535, 9773, 0)));
    assert_eq!(
        ns_list.resolve_16bit("Light Blue"),
        Some((44461, 55512, 59110))
    );
    assert_eq!(
        ns_list.resolve_defined_16bit("light blue"),
        Some((44460, 55511, 59109))
    );
    // Names absent from `ns_entries` still fall back to `etc/rgb.txt`.
    assert_eq!(ns_list.resolve_16bit("Grey50"), Some((32639, 32639, 32639)));

    // Win32 (`x_to_w32_color` / `Fxw_color_values`, `src/w32fns.c:931-973, 6726-6729`,
    // UNATTESTED against a Windows GNU Emacs 31.1 binary):
    // logical entries searched in reverse enumeration order (GNU conses onto front),
    // 8-bit truncation of numeric specs, trailing-digit stripping, no trimming.
    let win32 = PlatformColorMap::win32(vec![
        ("SystemWindowText".into(), (1, 2, 3)),
        ("SystemWindowText".into(), (12, 34, 56)),
        ("SystemWindow".into(), (255, 250, 240)),
        ("red".into(), (1, 2, 3)),
    ]);

    assert_eq!(
        win32.resolve_16bit("SystemWindowText"),
        Some((12 * 257, 34 * 257, 56 * 257))
    );
    assert_eq!(
        win32.resolve_16bit("systemwindowtext"),
        Some((12 * 257, 34 * 257, 56 * 257))
    );
    assert_eq!(
        win32.resolve_16bit("SYSTEMWINDOW"),
        Some((255 * 257, 250 * 257, 240 * 257))
    );
    assert_eq!(win32.resolve_rgb8("systemwindowtext"), Some((12, 34, 56)));
    // Logical entries precede rgb.txt, matching GNU `add_system_logical_colors_to_map`.
    assert_eq!(win32.resolve_rgb8("red"), Some((1, 2, 3)));
    // Numeric specs precede named lookup and truncate to 8-bit on W32.
    assert_eq!(win32.resolve_16bit("#00ff00"), Some((0, 65535, 0)));
    assert_eq!(win32.resolve_16bit("#000100020003"), Some((0, 0, 0)));
    assert_eq!(win32.resolve_16bit("rgb:ff/00/00"), Some((65535, 0, 0)));
    assert_eq!(win32.resolve_16bit("RGB:ff/00/00"), None);
    assert_eq!(win32.resolve_16bit("RGBI:1/0/0"), None);
    assert_eq!(win32.resolve_16bit("1 0 0"), None);
    // Trailing-digit stripping fallback (`src/w32fns.c:954-969`), exact match still wins.
    assert_eq!(win32.resolve_rgb8("red7"), Some((1, 2, 3)));
    assert_eq!(win32.resolve_rgb8("SystemWindow2"), Some((255, 250, 240)));
    assert_eq!(win32.resolve_rgb8("gray50"), Some((127, 127, 127)));
    // No leading/trailing whitespace trimming.
    assert_eq!(win32.resolve_16bit(" red"), None);
    assert_eq!(win32.resolve_16bit("red "), None);
    assert_eq!(win32.resolve_rgb8("light blue"), Some((173, 216, 230)));
    assert_eq!(win32.resolve_16bit("SystemNoSuchColor"), None);
}
