use super::*;

/// Which pixel sizes the PNG at PATH declares, from its IHDR chunk.
fn png_dimensions(path: &Path) -> (u32, u32) {
    let bytes = fs::read(path).expect("rendered PNG");
    assert_eq!(
        &bytes[..8],
        b"\x89PNG\r\n\x1a\n",
        "{}: PNG magic",
        path.display()
    );
    assert_eq!(&bytes[12..16], b"IHDR", "{}: IHDR first", path.display());
    (
        u32::from_be_bytes(bytes[16..20].try_into().expect("width bytes")),
        u32::from_be_bytes(bytes[20..24].try_into().expect("height bytes")),
    )
}

fn pixel(pixmap: &resvg::tiny_skia::Pixmap, x: u32, y: u32) -> (u8, u8, u8, u8) {
    let px = pixmap
        .pixel(x, y)
        .unwrap_or_else(|| panic!("pixel ({x}, {y}) out of bounds"));
    let rgba = px.demultiply();
    (rgba.red(), rgba.green(), rgba.blue(), rgba.alpha())
}

#[test]
fn render_window_icon_writes_the_exact_macos_icon_family() {
    let repo_root = crate::repository_root();
    let out_dir = tempfile::tempdir().expect("tempdir for iconset");
    render_iconset(
        &repo_root.join(CANONICAL_ICON),
        out_dir.path(),
        IconLayout::MacOsTile,
    )
    .expect("render iconset");

    for &(name, size) in ICONSET {
        let path = out_dir.path().join(name);
        assert!(path.is_file(), "{name} must be written");
        assert_eq!(
            png_dimensions(&path),
            (size, size),
            "{name} must be {size}x{size}"
        );
    }

    // `iconutil` rejects an iconset with extra entries, so the family is
    // exactly the table above.
    let entries: Vec<String> = fs::read_dir(out_dir.path())
        .expect("read iconset")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(entries.len(), ICONSET.len());
}

#[test]
fn macos_tile_layout_matches_apple_hig_bounds_margins_and_shadow() {
    let repo_root = crate::repository_root();
    let out_dir = tempfile::tempdir().expect("tempdir for iconset");
    render_iconset(
        &repo_root.join(CANONICAL_ICON),
        out_dir.path(),
        IconLayout::MacOsTile,
    )
    .expect("render macos-tile iconset");

    let pixmap = resvg::tiny_skia::Pixmap::load_png(out_dir.path().join("icon_512x512@2x.png"))
        .expect("load 1024x1024 PNG");
    assert_eq!((pixmap.width(), pixmap.height()), (1024, 1024));

    // Outer canvas edges and corners must remain completely transparent so the
    // Dock does not clip or crowd the icon.
    for (x, y) in [
        (0, 0),
        (1023, 0),
        (0, 1023),
        (1023, 1023),
        (512, 0),
        (512, 40),
        (0, 512),
        (40, 512),
        (1023, 512),
        (512, 1023),
    ] {
        let (_, _, _, a) = pixel(&pixmap, x, y);
        assert_eq!(a, 0, "outer margin pixel ({x}, {y}) must be transparent");
    }

    // Solid 824x824 plate spans [100, 924] on both axes.
    for (x, y) in [(512, 104), (512, 920), (104, 512), (920, 512)] {
        let (_, _, _, a) = pixel(&pixmap, x, y);
        assert_eq!(a, 255, "plate interior ({x}, {y}) must be fully opaque");
    }

    // Continuous-curvature squircle rounds the corners smoothly: (135, 135) is
    // outside the corner while (165, 165) is solidly inside the tile.
    let (_, _, _, outside_corner_a) = pixel(&pixmap, 135, 135);
    assert!(
        outside_corner_a < 40,
        "squircle corner outside (135, 135) must not be solid (alpha={outside_corner_a})"
    );
    let (_, _, _, inside_corner_a) = pixel(&pixmap, 165, 165);
    assert_eq!(
        inside_corner_a, 255,
        "squircle corner inside (165, 165) must be opaque"
    );

    // Subtle downward drop shadow sits beneath the bottom edge (y=924) and is
    // stronger below the tile than above it.
    let (_, _, _, bottom_shadow_a) = pixel(&pixmap, 512, 932);
    let (_, _, _, top_shadow_a) = pixel(&pixmap, 512, 92);
    assert!(
        (10..=80).contains(&bottom_shadow_a),
        "expected subtle bottom drop shadow at (512, 932), got alpha={bottom_shadow_a}"
    );
    assert!(
        bottom_shadow_a > top_shadow_a,
        "downward drop shadow must be stronger below ({bottom_shadow_a}) than above ({top_shadow_a})"
    );

    // Light neutral tile margin between the squircle top (100) and emblem top (188).
    let (r, g, b, a) = pixel(&pixmap, 512, 140);
    assert_eq!(a, 255);
    assert!(
        r >= 235 && g >= 235 && b >= 235,
        "tile backdrop at (512, 140) should be light neutral, got rgba=({r},{g},{b},{a})"
    );

    // Canonical purple/orange taijitu emblem is rendered centered inside the tile.
    let (r_hi, g_hi, b_hi, a_hi) = pixel(&pixmap, 400, 400);
    let (r_lo, g_lo, b_lo, a_lo) = pixel(&pixmap, 620, 620);
    assert_eq!(a_hi, 255);
    assert_eq!(a_lo, 255);
    let hi_chroma = r_hi.max(g_hi).max(b_hi) - r_hi.min(g_hi).min(b_hi);
    let lo_chroma = r_lo.max(g_lo).max(b_lo) - r_lo.min(g_lo).min(b_lo);
    assert!(
        hi_chroma > 30 || lo_chroma > 30,
        "expected saturated canonical emblem pixels inside the tile, got ({r_hi},{g_hi},{b_hi}) and ({r_lo},{g_lo},{b_lo})"
    );
}

#[test]
fn full_bleed_layout_fills_canvas_edges_without_tile_padding() {
    let repo_root = crate::repository_root();
    let out_dir = tempfile::tempdir().expect("tempdir for full-bleed iconset");
    render_iconset(
        &repo_root.join(CANONICAL_ICON),
        out_dir.path(),
        IconLayout::FullBleed,
    )
    .expect("render full-bleed iconset");

    let pixmap = resvg::tiny_skia::Pixmap::load_png(out_dir.path().join("icon_512x512@2x.png"))
        .expect("load 1024x1024 full-bleed PNG");
    for (x, y) in [(512, 4), (512, 1019), (4, 512), (1019, 512)] {
        let (_, _, _, a) = pixel(&pixmap, x, y);
        assert_eq!(
            a, 255,
            "full-bleed circular icon must reach cardinal edge ({x}, {y})"
        );
    }
}

#[test]
fn render_window_icon_refuses_arguments_it_does_not_understand() {
    let repo_root = crate::repository_root();
    let error = run(&repo_root, [std::ffi::OsString::from("--nope")])
        .expect_err("unknown argument must be refused");
    assert!(error.to_string().contains("--nope"), "{error}");
    let error = run(&repo_root, std::iter::empty()).expect_err("missing --out-dir must be refused");
    assert!(error.to_string().contains("--out-dir"), "{error}");

    let out_dir = tempfile::tempdir().expect("tempdir");
    let error = run(
        &repo_root,
        [
            std::ffi::OsString::from("--out-dir"),
            out_dir.path().as_os_str().to_os_string(),
            std::ffi::OsString::from("--layout"),
            std::ffi::OsString::from("not-a-layout"),
        ],
    )
    .expect_err("invalid --layout must be refused");
    let msg = error.to_string();
    assert!(msg.contains("not-a-layout"), "{msg}");
    assert!(msg.contains("macos-tile"), "{msg}");
    assert!(msg.contains("full-bleed"), "{msg}");

    let error = run(
        &repo_root,
        [
            std::ffi::OsString::from("--out-dir"),
            out_dir.path().as_os_str().to_os_string(),
            std::ffi::OsString::from("--layout"),
        ],
    )
    .expect_err("missing --layout value must be refused");
    assert!(error.to_string().contains("--layout"), "{error}");
}
