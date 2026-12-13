use super::*;

/// The face foreground every decode in this file passes as GNU's fallback.
const FALLBACK: [u8; 3] = [0xff, 0xff, 0xff];

#[test]
fn test_basic_xpm3() {
    let xpm = br#"/* XPM */
static char * test[] = {
"4 4 2 1",
"  c None",
"X c #FF0000",
"XXXX",
"X  X",
"X  X",
"XXXX"
};"#;
    let result = decode_xpm_data(xpm, FALLBACK);
    assert!(result.is_some());
    let (w, h, rgba) = result.unwrap();
    assert_eq!(w, 4);
    assert_eq!(h, 4);
    assert_eq!(rgba.len(), 64); // 4*4*4
    // Top-left pixel should be red
    assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
    // Second pixel in second row should be transparent
    assert_eq!(&rgba[(4 + 1) * 4..(4 + 1) * 4 + 4], &[0, 0, 0, 0]);
}

#[test]
fn test_query_dimensions() {
    let xpm = br#"/* XPM */
static char * test[] = {
"10 20 2 1",
"  c None",
"X c #000000",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX",
"XXXXXXXXXX"
};"#;
    let dims = query_xpm_dimensions(xpm);
    assert_eq!(dims, Some((10, 20)));
}

/// `None` and the plain names, through the decoder. The value syntaxes
/// themselves are pinned in `neomacs-display-protocol`'s `x11_colors` tests,
/// which is the table the face path reads too.
#[test]
fn test_named_colors() {
    assert_eq!(decode_one_pixel("None"), [0, 0, 0, 0]);
    assert_eq!(decode_one_pixel("white"), [255, 255, 255, 255]);
    assert_eq!(decode_one_pixel("black"), [0, 0, 0, 255]);
    assert_eq!(decode_one_pixel("red"), [255, 0, 0, 255]);
    assert_eq!(decode_one_pixel("#FFFF00000000"), [255, 0, 0, 255]);
}

/// One 1x1 XPM whose only color key is `a`, defined by VALUE — the text after
/// the `c` key, which may contain spaces (`light blue`).
fn one_pixel_xpm(value: &str) -> String {
    format!("/* XPM */\nstatic char *sample[] = {{\n\"1 1 1 1\",\n\"a c {value}\",\n\"a\"\n}};\n")
}

fn decode_one_pixel(value: &str) -> [u8; 4] {
    let xpm = one_pixel_xpm(value);
    let (width, height, rgba) = decode_xpm_data(xpm.as_bytes(), FALLBACK).expect("1x1 XPM decodes");
    assert_eq!((width, height), (1, 1));
    rgba[..4].try_into().expect("one pixel")
}

/// GNU does not put an unresolvable color into the color table, and paints
/// those pixels with the frame's foreground pixel (src/image.c:6512-6513,
/// 6537-6538); a pixel key the table never defined behaves the same way. Black
/// is not that color, so substituting it made the failure invisible.
#[test]
fn unresolvable_colors_take_the_frame_foreground_not_black() {
    let foreground = [0x12, 0x34, 0x56];
    let xpm = one_pixel_xpm("aqua"); // a CSS name `etc/rgb.txt` never defined
    let (width, height, rgba) = decode_xpm_data(xpm.as_bytes(), foreground).expect("decodes");
    assert_eq!((width, height), (1, 1));
    // GNU's fallback is opaque; the parameter cannot carry an alpha to lose.
    assert_eq!(&rgba[..4], &[0x12, 0x34, 0x56, 0xff]);
}

/// GNU resolves XPM color values through the frame terminal's
/// `defined_color_hook` (src/image.c:6503-6511), and that hook's name database
/// is the X11 `rgb.txt` data on every platform: XParseColor against the
/// server's database under X, `etc/rgb.txt` through `x-load-color-file` on
/// NS/W32/Android. A named color must therefore decode to the database's
/// bytes, not to a private palette's.
#[test]
fn named_colors_resolve_through_the_x11_rgb_database() {
    // gray0..gray100 are what XPM artwork uses for detail shading — e.g.
    // nyan-mode's nyan.xpm and GNU's own etc/images/commit.xpm (issue #545).
    // rgb.txt: gray14 = 36,36,36, gray50 = 127,127,127, gray75 = 191,191,191.
    assert_eq!(decode_one_pixel("gray14"), [0x24, 0x24, 0x24, 255]);
    assert_eq!(decode_one_pixel("gray50"), [0x7f, 0x7f, 0x7f, 255]);
    assert_eq!(decode_one_pixel("gray75"), [0xbf, 0xbf, 0xbf, 255]);
    // X11's `green` is pure green (CSS's is #008000) and X11's `maroon` is
    // #b03060 (CSS's is #800000) — the hex controls the report compares.
    assert_eq!(decode_one_pixel("green"), [0x00, 0xff, 0x00, 255]);
    assert_eq!(decode_one_pixel("maroon"), [0xb0, 0x30, 0x60, 255]);
    // XParseColor and the W32 map both match names case-insensitively.
    assert_eq!(decode_one_pixel("GRAY14"), [0x24, 0x24, 0x24, 255]);
}

/// GNU's color-line loop joins tokens until one of them is a color key
/// (src/image.c:6459-6485), so `light blue` reaches the database as one name
/// instead of stopping at `light`.
#[test]
fn multi_word_color_names_span_every_token_before_the_next_key() {
    assert_eq!(decode_one_pixel("light blue"), [0xad, 0xd8, 0xe6, 255]);
    assert_eq!(decode_one_pixel("dark sea green"), [0x8f, 0xbc, 0x8f, 255]);
    // The value ends where the next key begins, so trailing keys still parse:
    // `m black` after `light blue` leaves the `c` value intact.
    assert_eq!(
        decode_one_pixel("light blue m #000000"),
        [0xad, 0xd8, 0xe6, 255]
    );
}

/// GNU `parse_color_spec` accepts 1..=4 hex digits per channel
/// (src/xfaces.c:984-1017); `#RRRGGGBBB` (9 digits) is the 12-bit form XPM
/// tooling emits, and dropping it painted those pixels black.
#[test]
fn hex_color_values_cover_every_x11_channel_width() {
    assert_eq!(decode_one_pixel("#abc"), [0xaa, 0xbb, 0xcc, 255]);
    assert_eq!(decode_one_pixel("#aabbcc"), [0xaa, 0xbb, 0xcc, 255]);
    assert_eq!(decode_one_pixel("#fff000000"), [0xff, 0x00, 0x00, 255]);
    assert_eq!(decode_one_pixel("#000fff000"), [0x00, 0xff, 0x00, 255]);
    assert_eq!(decode_one_pixel("#ffff00000000"), [0xff, 0x00, 0x00, 255]);
}

/// The other numeric forms GNU's hook accepts, which an XPM `c` value may
/// carry: `rgb:R/G/B` (hex components) and `rgbi:R/G/B` (floats in [0,1]).
#[test]
fn rgb_and_rgbi_color_values_resolve_like_gnu() {
    assert_eq!(decode_one_pixel("rgb:f/0/0"), [0xff, 0x00, 0x00, 255]);
    assert_eq!(decode_one_pixel("rgb:ff/00/00"), [0xff, 0x00, 0x00, 255]);
    assert_eq!(decode_one_pixel("rgb:abc/def/012"), [0xab, 0xde, 0x01, 255]);
    assert_eq!(decode_one_pixel("rgbi:0/1/0"), [0x00, 0xff, 0x00, 255]);
    assert_eq!(
        decode_one_pixel("rgbi:0.5/0.5/0.5"),
        [0x80, 0x80, 0x80, 255]
    );
}

/// The reported asset: the grayNN ladder in the palette of the shipped
/// `etc/images/commit.xpm` must arrive as rgb.txt's values. Pre-fix every one
/// of them decoded to black, which is the shadow the report's screenshot shows.
#[test]
fn shipped_commit_xpm_keeps_its_named_gray_ladder() {
    let path = neomacs_infra::workspace_root().join("etc/images/commit.xpm");
    let (width, height, rgba) = decode_xpm_file(&path, FALLBACK).expect("commit.xpm decodes");
    assert!(width > 0 && height > 0);
    let painted: std::collections::HashSet<[u8; 3]> = rgba
        .chunks_exact(4)
        .map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect();
    // The named entries this file's pixel data actually paints, with rgb.txt's
    // values for them.
    for (name, expected) in [
        ("gray13", [33, 33, 33]),
        ("gray14", [36, 36, 36]),
        ("gray25", [64, 64, 64]),
        ("gray75", [191, 191, 191]),
        ("gray98", [250, 250, 250]),
        ("white", [255, 255, 255]),
    ] {
        assert!(
            painted.contains(&expected),
            "{name} is not painted as {expected:?} in {}",
            path.display()
        );
    }
}

#[test]
fn test_multi_cpp() {
    // chars_per_pixel = 2
    let xpm = br###"/* XPM */
static char * test[] = {
"2 2 3 2",
".. c #FFFFFF",
"## c #000000",
"   c None",
"..##",
"##.."
};"###;
    let result = decode_xpm_data(xpm, FALLBACK);
    assert!(result.is_some());
    let (w, h, rgba) = result.unwrap();
    assert_eq!(w, 2);
    assert_eq!(h, 2);
    // (0,0) = white
    assert_eq!(&rgba[0..4], &[255, 255, 255, 255]);
    // (1,0) = black
    assert_eq!(&rgba[4..8], &[0, 0, 0, 255]);
    // (0,1) = black
    assert_eq!(&rgba[8..12], &[0, 0, 0, 255]);
    // (1,1) = white
    assert_eq!(&rgba[12..16], &[255, 255, 255, 255]);
}

/// #895: exact `gamegrid-xpm` 16x16 cell (from `lisp/play/gamegrid.el:100-125`),
/// whose palette uses only symbolic `s` keys (`+ s col1`, `. s col2`, `- s col3`)
/// resolved through `:color-symbols`.
#[test]
fn xpm_color_symbols_decodes_gamegrid_tetris_glyph() {
    let xpm = br#"/* XPM */
static char *noname[] = {
"16 16 3 1",
"+ s col1",
". s col2",
"- s col3",
"---------------+",
"--------------++",
"--............++",
"--............++",
"--............++",
"--............++",
"--............++",
"--............++",
"--............++",
"--............++",
"--............++",
"--............++",
"--............++",
"--............++",
"-+++++++++++++++",
"++++++++++++++++"
};"#;

    let symbols = ImageColorSymbols::from_entries(vec![
        ("col1".into(), "#999900".into()),
        ("col2".into(), "#cccc00".into()),
        ("col3".into(), "#ffff00".into()),
    ]);
    let fallback = [0x12, 0x34, 0x56];
    let (w, h, rgba) =
        decode_xpm_data_with_symbols(xpm, fallback, &symbols).expect("gamegrid XPM decodes");
    assert_eq!((w, h), (16, 16));
    let px = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * 16 + x) * 4;
        rgba[i..i + 4].try_into().unwrap()
    };
    // Top-left (`-` -> col3), center (`.` -> col2), bottom-right (`+` -> col1).
    assert_eq!(px(0, 0), [0xff, 0xff, 0x00, 255]);
    assert_eq!(px(8, 8), [0xcc, 0xcc, 0x00, 255]);
    assert_eq!(px(15, 15), [0x99, 0x99, 0x00, 255]);

    // Without `:color-symbols`, GNU omits unresolved keys from the color table
    // and paints them with `FRAME_FOREGROUND_PIXEL` (`fallback`), never white.
    let (_, _, missing_rgba) = decode_xpm_data(xpm, fallback).expect("decodes with fallback");
    assert!(
        missing_rgba
            .chunks_exact(4)
            .all(|pixel| pixel == [0x12, 0x34, 0x56, 255]),
        "missing :color-symbols must paint frame foreground fallback"
    );
}

/// #895: GNU `xpm_load_image` (`src/image.c:6473-6538`) `:color-symbols`
/// precedence, `None` transparency, X11 names, unresolvable fallback to `c`,
/// duplicate-entry first-wins (`Fassoc`), case sensitivity, multi-word symbol
/// names, and first-`s`-key precedence.
#[test]
fn xpm_color_symbols_override_priority_and_fallbacks() {
    let xpm = br#"/* XPM */
static char *prio[] = {
"8 1 8 1",
"a s col1 c #ff0000",
"b s bg c #ff0000",
"c s named c #ff0000",
"d s broken c #112233",
"e s missing c #445566",
"f s only_missing",
"g s my bg c #ff0000",
"h s first s second c #ff0000",
"abcdefgh"
};"#;

    let symbols = ImageColorSymbols::from_entries(vec![
        ("col1".into(), "#00ff00".into()),
        ("col1".into(), "#0000ff".into()), // duplicate: first Fassoc wins
        ("Col1".into(), "#ffffff".into()), // wrong case
        ("bg".into(), "None".into()),
        ("named".into(), "gray50".into()),
        ("broken".into(), "not-a-real-color".into()),
        ("my bg".into(), "#abcdef".into()),
        ("first".into(), "#102030".into()),
        ("second".into(), "#405060".into()),
    ]);
    let fallback = [0xaa, 0xbb, 0xcc];
    let (w, h, rgba) =
        decode_xpm_data_with_symbols(xpm, fallback, &symbols).expect("priority XPM decodes");
    assert_eq!((w, h), (8, 1));
    let px = |x: usize| -> [u8; 4] { rgba[x * 4..(x + 1) * 4].try_into().unwrap() };

    // a: `:color-symbols` overrides `c`, first duplicate entry wins.
    assert_eq!(px(0), [0x00, 0xff, 0x00, 255]);
    // b: `:color-symbols` "None" overrides `c` to transparent.
    assert_eq!(px(1), [0x00, 0x00, 0x00, 0]);
    // c: `:color-symbols` X11 named color resolves via rgb.txt (`gray50` = 127).
    assert_eq!(px(2), [0x7f, 0x7f, 0x7f, 255]);
    // d: unresolvable `:color-symbols` value falls through to `c #112233`.
    assert_eq!(px(3), [0x11, 0x22, 0x33, 255]);
    // e: symbol absent from `:color-symbols` falls through to `c #445566`.
    assert_eq!(px(4), [0x44, 0x55, 0x66, 255]);
    // f: symbol absent and no `c` falls back to frame foreground.
    assert_eq!(px(5), [0xaa, 0xbb, 0xcc, 255]);
    // g: multi-word symbol name matches `"my bg"`.
    assert_eq!(px(6), [0xab, 0xcd, 0xef, 255]);
    // h: first `s` key wins over second `s` key (`if (NILP (symbol_color))`).
    assert_eq!(px(7), [0x10, 0x20, 0x30, 255]);

    // Case sensitivity: `"Col1"` does not match `"col1"`.
    let case_xpm = br#"/* XPM */
static char *c[] = {
"1 1 1 1",
"a s col1 c #ff0000",
"a"
};"#;
    let wrong_case = ImageColorSymbols::from_entries(vec![("Col1".into(), "#00ff00".into())]);
    let (_, _, case_rgba) =
        decode_xpm_data_with_symbols(case_xpm, fallback, &wrong_case).expect("decodes");
    assert_eq!(&case_rgba[..4], &[0xff, 0x00, 0x00, 255]);
}

#[test]
fn xpm_resolves_platform_logical_colors_and_color_symbols() {
    let xpm = br#"/* XPM */
static char *win[] = {
"3 1 3 1",
"a c SystemWindow",
"b s sym c #010203",
"c c SystemWindowText",
"abc"
};"#;
    let symbols = ImageColorSymbols::from_entries(vec![("sym".into(), "SystemHighlight2".into())]);
    let fallback = [0xaa, 0xbb, 0xcc];

    // Under Win32, XPM color-table names and `:color-symbols` resolve through
    // `PlatformColorMap` (including trailing-digit stripping, GNU
    // `xpm_load_image`, `src/image.c:6496, 6507`, UNATTESTED on Windows).
    let win32 = neomacs_display_protocol::PlatformColorMap::win32(vec![
        ("SystemWindow".into(), (240, 241, 242)),
        ("SystemWindowText".into(), (10, 20, 30)),
        ("SystemHighlight".into(), (0, 120, 215)),
    ]);
    let (w, h, rgba) =
        decode_xpm_data_with_colors(xpm, fallback, &symbols, &win32).expect("Win32 XPM decodes");
    assert_eq!((w, h), (3, 1));
    assert_eq!(&rgba[0..4], &[240, 241, 242, 255]);
    assert_eq!(&rgba[4..8], &[0, 120, 215, 255]);
    assert_eq!(&rgba[8..12], &[10, 20, 30, 255]);

    // Under X11 (empty platform map), `SystemWindow` / `SystemWindowText` are
    // unresolved -> frame foreground fallback, while `:color-symbols`
    // unresolvable `"SystemHighlight2"` falls through to `c #010203`.
    let x11 = neomacs_display_protocol::PlatformColorMap::empty();
    let (_, _, x11_rgba) =
        decode_xpm_data_with_colors(xpm, fallback, &symbols, &x11).expect("X11 XPM decodes");
    assert_eq!(&x11_rgba[0..4], &[0xaa, 0xbb, 0xcc, 255]);
    assert_eq!(&x11_rgba[4..8], &[0x01, 0x02, 0x03, 255]);
    assert_eq!(&x11_rgba[8..12], &[0xaa, 0xbb, 0xcc, 255]);
}

#[test]
fn huge_header_xpm3_and_xpm2_return_none_before_allocating() {
    // Repro for B1: header claims width 4294967295 x 16384 (~281 TB RGBA) with
    // short 1-byte pixel rows. Must reject cleanly without aborting.
    let mut xpm3 = String::from(
        "/* XPM */\nstatic char * evil[] = {\n\"4294967295 16384 1 1\",\n\". c #ff0000\",\n",
    );
    for _ in 0..16384 {
        xpm3.push_str("\".\",\n");
    }
    xpm3.push_str("};\n");
    assert_eq!(decode_xpm_data(xpm3.as_bytes(), FALLBACK), None);

    // Same shape in XPM2 format.
    let mut xpm2 = String::from("! XPM2\n4294967295 64 1 1\n. c #ff0000\n");
    for _ in 0..64 {
        xpm2.push_str(".\n");
    }
    assert_eq!(decode_xpm_data(xpm2.as_bytes(), FALLBACK), None);

    // Overflow in width * cpp or 1 + ncolors + height must also return None.
    let overflow_xpm = b"/* XPM */\nstatic char * ov[] = {\n\"4294967295 1 1 4294967295\",\n\". c #000000\",\n\".\"};\n";
    assert_eq!(decode_xpm_data(overflow_xpm, FALLBACK), None);
}
