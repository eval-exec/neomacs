//! Render the canonical window icon into a macOS `.iconset`.
//!
//! macOS has no SVG icon format: app and volume icons must be `.icns`, which
//! `iconutil` assembles from an `.iconset` directory.  This command produces
//! that directory with the SAME renderer the runtime window icon uses
//! (`neomacs-display-runtime` embeds the identical SVG and rasterizes it with
//! `resvg`), so the bundle icon, the DMG volume icon and the in-app window
//! icon can never be three drifting pictures.
//!
//! By default (`--layout macos-tile`), the canonical emblem is framed inside
//! Apple's macOS HIG `824x824` continuous-curvature squircle on a `1024x1024`
//! canvas (`100px` transparent margin on all four sides) with a light neutral
//! tile gradient and soft drop shadow so the bundle icon sits naturally next
//! to native macOS apps in the Dock and Finder.  `--layout full-bleed`
//! renders the source SVG edge-to-edge without macOS framing.
//!
//! Every representation is rendered from vector geometry at its exact pixel
//! size; none is a bitmap upscale.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use strum::{Display, EnumString, VariantNames};

use crate::Result;

/// The canonical icon: the exact SVG the runtime embeds for its window icon.
///
/// `crates/neomacs-display-runtime/src/window_icon.rs` `include_bytes!`s this
/// path; the Linux desktop packagers install the same bytes (ledger 195's
/// `packaging must install the exact SVG embedded by the runtime` test).
pub(crate) const CANONICAL_ICON: &str = "crates/neomacs-display-runtime/assets/window-icon.svg";

/// Committed multi-resolution Windows `.ico` generated deterministically from
/// [`CANONICAL_ICON`] and embedded into `neomacs.exe` and `runneomacs.exe`.
#[cfg(test)]
pub(crate) const CANONICAL_WINDOWS_ICO: &str = "assets/neomacs.ico";

/// Standard Windows icon sizes: 32-bit BGRA DIB for small/medium sizes and
/// PNG-in-ICO for 256x256 HiDPI rendering.
const WINDOWS_ICO_SIZES: &[u32] = &[16, 24, 32, 48, 64, 256];

/// The icon family `iconutil` requires, in its spelling.
const ICONSET: &[(&str, u32)] = &[
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
];

/// Framing policy applied when rasterizing the source SVG into `.iconset` PNGs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, EnumString, Display, VariantNames)]
pub(crate) enum IconLayout {
    /// Apple macOS HIG `824x824` continuous-curvature squircle tile centered on
    /// a `1024x1024` canvas (`100px` transparent margin) with a light neutral
    /// surface and soft drop shadow, framing the canonical emblem.
    #[default]
    #[strum(serialize = "macos-tile")]
    MacOsTile,
    /// Direct edge-to-edge vector rasterization with no background tile or
    /// outer transparent margin.
    #[strum(serialize = "full-bleed")]
    FullBleed,
}

/// Geometry and optical specification for the macOS app icon tile in
/// `1024x1024` reference coordinates.
///
/// Plate bounds (`[100, 924]`, `824x824`) and continuous-corner ratios match
/// Apple's macOS app icon template (`RoundedRectangle(cornerRadius: 185.4,
/// style: .continuous)` on an `824x824` plate inside `1024x1024`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MacOsTileSpec {
    pub(crate) canvas_size: f32,
    pub(crate) plate_inset: f32,
    pub(crate) plate_size: f32,
    pub(crate) corner_radius: f32,
    pub(crate) emblem_size: f32,
    pub(crate) shadow_offset_y: f32,
    pub(crate) shadow_blur_sigma: f32,
    pub(crate) shadow_opacity: f32,
}

impl MacOsTileSpec {
    /// Normalized CoreGraphics continuous-corner straight-edge join factor
    /// in units of `corner_radius`.
    const CONTINUOUS_CORNER_EDGE_JOIN: f32 = 1.528_665;

    /// Standard Apple macOS Dock/Finder icon tile specification.
    pub(crate) const APPLE_HIG: Self = {
        let spec = Self {
            canvas_size: 1024.0,
            plate_inset: 100.0,
            plate_size: 824.0,
            // 22.5% of the 824px plate matches Apple's macOS icon grid.
            corner_radius: 185.4,
            // 648px emblem centered inside the 824px plate leaves 88px of
            // uniform breathing room on every side (~78.6% of the plate width).
            emblem_size: 648.0,
            // Subtle downward elevation shadow well inside the 100px outer margin.
            shadow_offset_y: 12.0,
            shadow_blur_sigma: 14.0,
            shadow_opacity: 0.24,
        };
        assert!(spec.plate_inset * 2.0 + spec.plate_size == spec.canvas_size);
        assert!(spec.emblem_size > 0.0 && spec.emblem_size <= spec.plate_size);
        assert!(spec.corner_radius * 2.0 * Self::CONTINUOUS_CORNER_EDGE_JOIN < spec.plate_size);
        spec
    };

    /// Build the exact 8-way symmetric SVG path for Apple's CoreGraphics
    /// continuous-curvature rounded rectangle (`CALayerCornerCurve.continuous`).
    ///
    /// Each corner consists of three cubic Bézier segments joining the straight
    /// edges at `1.528665 * corner_radius` from the corner vertex.
    pub(crate) fn squircle_svg_path(&self) -> String {
        // Normalized CoreGraphics continuous-corner Bézier factors in units of
        // `corner_radius`, measured along the two edges meeting at a corner.
        const C1: f32 = 1.088_49;
        const C2: f32 = 0.868_407;
        const P1_NEAR: f32 = 0.074_911;
        const P1_FAR: f32 = 0.631_494;
        const C3_NEAR: f32 = 0.169_06;
        const C3_FAR: f32 = 0.372_824;

        let min = self.plate_inset;
        let max = self.plate_inset + self.plate_size;
        let r = self.corner_radius;

        let e = Self::CONTINUOUS_CORNER_EDGE_JOIN * r;
        let c1 = C1 * r;
        let c2 = C2 * r;
        let p1n = P1_NEAR * r;
        let p1f = P1_FAR * r;
        let c3n = C3_NEAR * r;
        let c3f = C3_FAR * r;

        // Walk clockwise starting from the top edge after the top-left corner.
        let mut d = String::with_capacity(512);
        let _ = write!(
            d,
            "M {x0:.4} {min:.4} \
             L {x1:.4} {min:.4} \
             C {tr_c1x:.4} {min:.4} {tr_c2x:.4} {min:.4} {tr_p1x:.4} {tr_p1y:.4} \
             C {tr_c3x:.4} {tr_c3y:.4} {tr_c4x:.4} {tr_c4y:.4} {tr_p2x:.4} {tr_p2y:.4} \
             C {max:.4} {tr_c5y:.4} {max:.4} {tr_c6y:.4} {max:.4} {y0:.4} \
             L {max:.4} {y1:.4} \
             C {max:.4} {br_c1y:.4} {max:.4} {br_c2y:.4} {br_p1x:.4} {br_p1y:.4} \
             C {br_c3x:.4} {br_c3y:.4} {br_c4x:.4} {br_c4y:.4} {br_p2x:.4} {br_p2y:.4} \
             C {br_c5x:.4} {max:.4} {br_c6x:.4} {max:.4} {x1:.4} {max:.4} \
             L {x0:.4} {max:.4} \
             C {bl_c1x:.4} {max:.4} {bl_c2x:.4} {max:.4} {bl_p1x:.4} {bl_p1y:.4} \
             C {bl_c3x:.4} {bl_c3y:.4} {bl_c4x:.4} {bl_c4y:.4} {bl_p2x:.4} {bl_p2y:.4} \
             C {min:.4} {bl_c5y:.4} {min:.4} {bl_c6y:.4} {min:.4} {y1:.4} \
             L {min:.4} {y0:.4} \
             C {min:.4} {tl_c1y:.4} {min:.4} {tl_c2y:.4} {tl_p1x:.4} {tl_p1y:.4} \
             C {tl_c3x:.4} {tl_c3y:.4} {tl_c4x:.4} {tl_c4y:.4} {tl_p2x:.4} {tl_p2y:.4} \
             C {tl_c5x:.4} {min:.4} {tl_c6x:.4} {min:.4} {x0:.4} {min:.4} Z",
            min = min,
            max = max,
            x0 = min + e,
            x1 = max - e,
            y0 = min + e,
            y1 = max - e,
            // Top-right corner
            tr_c1x = max - c1,
            tr_c2x = max - c2,
            tr_p1x = max - p1f,
            tr_p1y = min + p1n,
            tr_c3x = max - c3f,
            tr_c3y = min + c3n,
            tr_c4x = max - c3n,
            tr_c4y = min + c3f,
            tr_p2x = max - p1n,
            tr_p2y = min + p1f,
            tr_c5y = min + c2,
            tr_c6y = min + c1,
            // Bottom-right corner
            br_c1y = max - c1,
            br_c2y = max - c2,
            br_p1x = max - p1n,
            br_p1y = max - p1f,
            br_c3x = max - c3n,
            br_c3y = max - c3f,
            br_c4x = max - c3f,
            br_c4y = max - c3n,
            br_p2x = max - p1f,
            br_p2y = max - p1n,
            br_c5x = max - c2,
            br_c6x = max - c1,
            // Bottom-left corner
            bl_c1x = min + c1,
            bl_c2x = min + c2,
            bl_p1x = min + p1f,
            bl_p1y = max - p1n,
            bl_c3x = min + c3f,
            bl_c3y = max - c3n,
            bl_c4x = min + c3n,
            bl_c4y = max - c3f,
            bl_p2x = min + p1n,
            bl_p2y = max - p1f,
            bl_c5y = max - c2,
            bl_c6y = max - c1,
            // Top-left corner
            tl_c1y = min + c1,
            tl_c2y = min + c2,
            tl_p1x = min + p1n,
            tl_p1y = min + p1f,
            tl_c3x = min + c3n,
            tl_c3y = min + c3f,
            tl_c4x = min + c3f,
            tl_c4y = min + c3n,
            tl_p2x = min + p1f,
            tl_p2y = min + p1n,
            tl_c5x = min + c2,
            tl_c6x = min + c1,
        );
        d
    }

    /// Generate the vector SVG backdrop containing the soft drop shadow,
    /// light neutral tile surface gradient, and crisp subtle border.
    fn backdrop_svg(&self) -> String {
        let squircle = self.squircle_svg_path();
        let canvas = self.canvas_size;
        let top = self.plate_inset;
        let bottom = self.plate_inset + self.plate_size;
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {canvas} {canvas}" width="{canvas}" height="{canvas}">
  <defs>
    <filter id="tileShadow" filterUnits="userSpaceOnUse" x="0" y="0" width="{canvas}" height="{canvas}">
      <feDropShadow dx="0" dy="{dy}" stdDeviation="{sigma}" flood-color="#000000" flood-opacity="{opacity}"/>
    </filter>
    <linearGradient id="tileSurface" x1="0" y1="{top}" x2="0" y2="{bottom}" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="#ffffff"/>
      <stop offset="0.55" stop-color="#f7f7fa"/>
      <stop offset="1" stop-color="#e8e8f0"/>
    </linearGradient>
    <clipPath id="tileClip">
      <path d="{squircle}"/>
    </clipPath>
  </defs>
  <path d="{squircle}" fill="#ffffff" filter="url(#tileShadow)"/>
  <path d="{squircle}" fill="url(#tileSurface)"/>
  <path d="{squircle}" fill="none" stroke="#ffffff" stroke-opacity="0.7" stroke-width="4" clip-path="url(#tileClip)"/>
  <path d="{squircle}" fill="none" stroke="#000000" stroke-opacity="0.07" stroke-width="2"/>
</svg>"##,
            canvas = canvas,
            top = top,
            bottom = bottom,
            dy = self.shadow_offset_y,
            sigma = self.shadow_blur_sigma,
            opacity = self.shadow_opacity,
            squircle = squircle,
        )
    }

    /// Compute the transform that scales and centers `source` inside the
    /// emblem box of this tile at `target_px`.
    fn emblem_transform(
        &self,
        source: resvg::usvg::Size,
        target_px: u32,
    ) -> resvg::tiny_skia::Transform {
        let px_scale = target_px as f32 / self.canvas_size;
        let target_emblem = self.emblem_size * px_scale;
        let fit_scale = (target_emblem / source.width()).min(target_emblem / source.height());
        let scaled_w = source.width() * fit_scale;
        let scaled_h = source.height() * fit_scale;
        let offset_x = (target_px as f32 - scaled_w) * 0.5;
        let offset_y = (target_px as f32 - scaled_h) * 0.5;
        resvg::tiny_skia::Transform::from_scale(fit_scale, fit_scale)
            .post_translate(offset_x, offset_y)
    }
}

#[derive(Debug)]
enum OutputTarget {
    MacOsIconset {
        out_dir: PathBuf,
        layout: IconLayout,
    },
    WindowsIco {
        out_file: PathBuf,
    },
}

#[derive(Debug)]
struct RenderOptions {
    source: PathBuf,
    target: OutputTarget,
}

impl RenderOptions {
    fn parse(repo_root: &Path, args: impl IntoIterator<Item = std::ffi::OsString>) -> Result<Self> {
        let mut out_dir: Option<PathBuf> = None;
        let mut out_ico: Option<PathBuf> = None;
        let mut source: Option<PathBuf> = None;
        let mut layout: Option<IconLayout> = None;
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.to_string_lossy().as_ref() {
                "--out-dir" => {
                    let value = args.next().ok_or("--out-dir requires a path")?;
                    out_dir = Some(PathBuf::from(value));
                }
                "--out-ico" => {
                    let value = args.next().ok_or("--out-ico requires a path")?;
                    out_ico = Some(PathBuf::from(value));
                }
                "--source" => {
                    let value = args.next().ok_or("--source requires a path")?;
                    source = Some(PathBuf::from(value));
                }
                "--layout" => {
                    let value = args.next().ok_or("--layout requires a layout name")?;
                    let raw = value.to_string_lossy();
                    layout = Some(IconLayout::from_str(raw.as_ref()).map_err(|_| {
                        format!(
                            "render-window-icon: unknown --layout `{raw}` (expected one of: {})",
                            IconLayout::VARIANTS.join(", ")
                        )
                    })?);
                }
                other => {
                    return Err(format!("render-window-icon: unknown argument: {other}").into());
                }
            }
        }
        let target = match (out_dir, out_ico) {
            (Some(_), Some(_)) => {
                return Err(
                    "render-window-icon: --out-dir and --out-ico are mutually exclusive".into(),
                );
            }
            (Some(out_dir), None) => OutputTarget::MacOsIconset {
                out_dir,
                layout: layout.unwrap_or_default(),
            },
            (None, Some(out_file)) => {
                if layout.is_some() {
                    return Err(
                        "render-window-icon: --layout applies only to --out-dir macOS iconsets"
                            .into(),
                    );
                }
                OutputTarget::WindowsIco { out_file }
            }
            (None, None) => {
                return Err("render-window-icon requires --out-dir DIR or --out-ico FILE".into());
            }
        };
        let source = source.unwrap_or_else(|| repo_root.join(CANONICAL_ICON));
        Ok(Self { source, target })
    }
}

pub(crate) fn run(
    repo_root: &Path,
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<()> {
    let options = RenderOptions::parse(repo_root, args)?;
    match options.target {
        OutputTarget::MacOsIconset { out_dir, layout } => {
            render_iconset(&options.source, &out_dir, layout)?;
            println!("rendered macOS iconset ({layout}) at {}", out_dir.display());
        }
        OutputTarget::WindowsIco { out_file } => {
            render_windows_ico(&options.source, &out_file)?;
            println!("rendered Windows icon at {}", out_file.display());
        }
    }
    Ok(())
}

/// Parsed rendering strategy for one `.iconset` run, keeping per-layout state
/// tightly coupled so `MacOsTile` always owns its parsed backdrop tree.
enum PreparedLayout {
    MacOsTile {
        spec: MacOsTileSpec,
        backdrop: Box<resvg::usvg::Tree>,
    },
    FullBleed,
}

impl PreparedLayout {
    fn prepare(layout: IconLayout) -> Result<Self> {
        match layout {
            IconLayout::MacOsTile => {
                let spec = MacOsTileSpec::APPLE_HIG;
                let backdrop_svg = spec.backdrop_svg();
                let backdrop = resvg::usvg::Tree::from_data(
                    backdrop_svg.as_bytes(),
                    &resvg::usvg::Options::default(),
                )
                .map_err(|err| {
                    format!("internal macOS icon backdrop SVG failed to parse: {err}")
                })?;
                Ok(Self::MacOsTile {
                    spec,
                    backdrop: Box::new(backdrop),
                })
            }
            IconLayout::FullBleed => Ok(Self::FullBleed),
        }
    }

    fn render_png(&self, emblem: &resvg::usvg::Tree, size: u32, out: &Path) -> Result<()> {
        match self {
            Self::MacOsTile { spec, backdrop } => {
                render_macos_tile_png(backdrop.as_ref(), emblem, spec, size, out)
            }
            Self::FullBleed => render_full_bleed_png(emblem, size, out),
        }
    }
}

fn render_iconset(source: &Path, out_dir: &Path, layout: IconLayout) -> Result<()> {
    let svg = fs::read(source).map_err(|err| format!("{}: {err}", source.display()))?;
    let emblem_tree = resvg::usvg::Tree::from_data(&svg, &resvg::usvg::Options::default())
        .map_err(|err| format!("{}: {err}", source.display()))?;
    let prepared = PreparedLayout::prepare(layout)?;

    fs::create_dir_all(out_dir)?;
    for &(name, size) in ICONSET {
        prepared.render_png(&emblem_tree, size, &out_dir.join(name))?;
    }
    Ok(())
}

/// Rasterize the framed macOS tile backdrop with the canonical emblem centered
/// inside at one exact pixel size and write the PNG.
fn render_macos_tile_png(
    backdrop: &resvg::usvg::Tree,
    emblem: &resvg::usvg::Tree,
    spec: &MacOsTileSpec,
    size: u32,
    out: &Path,
) -> Result<()> {
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)
        .ok_or_else(|| format!("could not allocate a {size}x{size} pixmap"))?;

    let backdrop_scale = size as f32 / spec.canvas_size;
    let backdrop_transform =
        resvg::tiny_skia::Transform::from_scale(backdrop_scale, backdrop_scale);
    resvg::render(backdrop, backdrop_transform, &mut pixmap.as_mut());

    let emblem_transform = spec.emblem_transform(emblem.size(), size);
    resvg::render(emblem, emblem_transform, &mut pixmap.as_mut());

    pixmap
        .save_png(out)
        .map_err(|err| format!("{}: {err}", out.display()))?;
    Ok(())
}

fn render_full_bleed_pixmap(
    tree: &resvg::usvg::Tree,
    size: u32,
) -> Result<resvg::tiny_skia::Pixmap> {
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)
        .ok_or_else(|| format!("could not allocate a {size}x{size} pixmap"))?;
    let source = tree.size();
    let transform = resvg::tiny_skia::Transform::from_scale(
        size as f32 / source.width(),
        size as f32 / source.height(),
    );
    resvg::render(tree, transform, &mut pixmap.as_mut());
    Ok(pixmap)
}

/// Rasterize the tree edge-to-edge at one exact size and write the PNG.
///
/// Mirrors `neomacs-display-runtime/src/window_icon.rs`'s runtime
/// rasterization: a square pixmap and the vector scaled to fill it.
fn render_full_bleed_png(tree: &resvg::usvg::Tree, size: u32, out: &Path) -> Result<()> {
    let pixmap = render_full_bleed_pixmap(tree, size)?;
    pixmap
        .save_png(out)
        .map_err(|err| format!("{}: {err}", out.display()))?;
    Ok(())
}

/// Encode a square pixmap as a 32-bit BGRA bottom-up Win32 icon DIB
/// (`BITMAPINFOHEADER` + XOR color bitmap + 1-bpp AND mask).
fn encode_ico_dib_32bpp(pixmap: &resvg::tiny_skia::Pixmap) -> Vec<u8> {
    let width = pixmap.width();
    let height = pixmap.height();
    let xor_bytes = (width * height * 4) as usize;
    let mask_row_bytes = width.div_ceil(32) * 4;
    let and_bytes = (mask_row_bytes * height) as usize;
    let mut out = Vec::with_capacity(40 + xor_bytes + and_bytes);

    // BITMAPINFOHEADER (40 bytes). `biHeight` is 2x image height in ICO DIBs
    // because it covers both the XOR pixel map and the 1-bpp AND mask.
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((height * 2) as i32).to_le_bytes()); // biHeight
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&((xor_bytes + and_bytes) as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    // XOR bitmap: straight-alpha BGRA rows stored bottom-up.
    for y in (0..height).rev() {
        for x in 0..width {
            let rgba = pixmap
                .pixel(x, y)
                .expect("pixel within pixmap bounds")
                .demultiply();
            out.push(rgba.blue());
            out.push(rgba.green());
            out.push(rgba.red());
            out.push(rgba.alpha());
        }
    }

    // 1-bpp AND mask: bottom-up rows padded to 4-byte boundaries; bit = 1
    // marks fully transparent pixels for legacy shell fallback paths.
    for y in (0..height).rev() {
        let mut row = vec![0u8; mask_row_bytes as usize];
        for x in 0..width {
            let alpha = pixmap
                .pixel(x, y)
                .expect("pixel within pixmap bounds")
                .alpha();
            if alpha == 0 {
                row[(x / 8) as usize] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&row);
    }

    out
}

/// Render a canonical multi-resolution Windows `.ico` from SVG bytes.
pub(crate) fn render_windows_ico_bytes(svg: &[u8]) -> Result<Vec<u8>> {
    let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default())
        .map_err(|err| format!("SVG parse failed: {err}"))?;

    let mut payloads: Vec<(u32, Vec<u8>)> = Vec::with_capacity(WINDOWS_ICO_SIZES.len());
    for &size in WINDOWS_ICO_SIZES {
        let pixmap = render_full_bleed_pixmap(&tree, size)?;
        let bytes = if size >= 256 {
            pixmap
                .encode_png()
                .map_err(|err| format!("PNG encode for {size}x{size} ICO entry failed: {err}"))?
        } else {
            encode_ico_dib_32bpp(&pixmap)
        };
        payloads.push((size, bytes));
    }

    let count = u16::try_from(payloads.len()).map_err(|_| "too many ICO entries")?;
    let header_len = 6usize + payloads.len() * 16;
    let total_len = header_len + payloads.iter().map(|(_, p)| p.len()).sum::<usize>();
    let mut ico = Vec::with_capacity(total_len);

    // ICONDIR (6 bytes)
    ico.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (ICO)
    ico.extend_from_slice(&count.to_le_bytes()); // idCount

    // ICONDIRENTRY table (16 bytes each)
    let mut offset = u32::try_from(header_len).map_err(|_| "ICO header overflow")?;
    for (size, bytes) in &payloads {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        let len = u32::try_from(bytes.len()).map_err(|_| "ICO entry exceeds u32")?;
        ico.push(dim); // bWidth
        ico.push(dim); // bHeight
        ico.push(0); // bColorCount (0 for >= 8 bpp)
        ico.push(0); // bReserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        ico.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        ico.extend_from_slice(&len.to_le_bytes()); // dwBytesInRes
        ico.extend_from_slice(&offset.to_le_bytes()); // dwImageOffset
        offset = offset
            .checked_add(len)
            .ok_or("ICO payload offset overflow")?;
    }

    for (_, bytes) in payloads {
        ico.extend_from_slice(&bytes);
    }
    Ok(ico)
}

fn render_windows_ico(source: &Path, out_file: &Path) -> Result<()> {
    let svg = fs::read(source).map_err(|err| format!("{}: {err}", source.display()))?;
    let ico = render_windows_ico_bytes(&svg)?;
    if let Some(parent) = out_file.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    neomacs_atomic_publish::write_public_atomically(out_file, &ico)
        .map_err(|err| format!("{}: {err}", out_file.display()))?;
    Ok(())
}

#[cfg(test)]
#[path = "tests/window_icon_test.rs"]
mod tests;
