//! Geometric deformations applied by transition shaders.
//!
//! These are pure functions of a normalized progress value: they describe how a
//! surface bends, not when. They live in the renderer because they are how a
//! transition is *drawn*; the protocol crate names the effect, and the
//! compositor decides whether it runs.
//!
//! Moved here from `neomacs-display-protocol::scroll_animation`, whose only
//! remaining job is the effect and easing vocabulary.

use neomacs_display_protocol::types::Color;
use std::f32::consts::PI;

/// Simple 2D hash-based noise (deterministic, no external dependency).
pub fn noise2d(x: f32, y: f32) -> f32 {
    let n = (x * 12.9898 + y * 78.233).sin() * 43_758.547;
    n.fract()
}

/// Smooth noise with bilinear interpolation.
pub fn smooth_noise2d(x: f32, y: f32) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x.fract();
    let fy = y.fract();

    // Smoothstep
    let sx = fx * fx * (3.0 - 2.0 * fx);
    let sy = fy * fy * (3.0 - 2.0 * fy);

    let n00 = noise2d(ix as f32, iy as f32);
    let n10 = noise2d((ix + 1) as f32, iy as f32);
    let n01 = noise2d(ix as f32, (iy + 1) as f32);
    let n11 = noise2d((ix + 1) as f32, (iy + 1) as f32);

    let nx0 = n00 + sx * (n10 - n00);
    let nx1 = n01 + sx * (n11 - n01);

    nx0 + sy * (nx1 - nx0)
}

/// Compute parameters for the Wobbly/jelly effect.
///
/// Returns (x_offset, y_offset) for a given strip at normalized position `t`.
/// `eased_t` is the overall animation progress, `direction` is ±1.
pub fn wobbly_deform(
    _strip: usize,
    _num_strips: usize,
    t: f32,
    eased_t: f32,
    direction: f32,
    amplitude: f32,
) -> (f32, f32) {
    // Top moves first, bottom lags (or reverse for scroll-up)
    let strip_t = if direction > 0.0 { t } else { 1.0 - t };
    // Phase offset creates wave propagation
    let phase = strip_t * PI * 2.0 - eased_t * PI * 4.0;
    let damping = 1.0 - eased_t; // Dampen as animation progresses
    let x_offset = amplitude * phase.sin() * damping * (1.0 - strip_t);
    (x_offset, 0.0)
}

/// Compute parameters for the Liquid/fluid effect.
pub fn liquid_deform(
    _strip: usize,
    _num_strips: usize,
    t: f32,
    eased_t: f32,
    elapsed_secs: f32,
    amplitude: f32,
) -> (f32, f32) {
    let damping = 1.0 - eased_t;
    let nx = smooth_noise2d(t * 4.0 + elapsed_secs * 2.0, elapsed_secs * 1.5);
    let ny = smooth_noise2d(t * 3.0 + elapsed_secs * 1.8, elapsed_secs * 2.2 + 100.0);
    let x_offset = (nx - 0.5) * amplitude * 2.0 * damping;
    let y_offset = (ny - 0.5) * amplitude * damping;
    (x_offset, y_offset)
}

/// Which corner of the page is picked up.
///
/// A horizontal turn peels the bottom corner of that side. A vertical turn
/// peels the right corner of that side. This is the book-page fold used by
/// turn.js and StPageFlip: the crease is the perpendicular bisector of the
/// segment from the corner's rest position to where it has been carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageFlipEdge {
    Left,
    Right,
    Top,
    Bottom,
}

/// A point in page-local pixels. `y` grows downward.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

impl Pt {
    fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y
    }

    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y)
    }

    fn mul(self, scale: f32) -> Self {
        Self::new(self.x * scale, self.y * scale)
    }

    fn len(self) -> f32 {
        self.dot(self).sqrt()
    }
}

/// One frame of a corner peel.
///
/// `still` is the outgoing page that has not folded. `hole` is the corner
/// that has left the table, so the incoming page shows there. `flap` is the
/// back of that corner, reflected across the crease. `shadow` quads lie in
/// the hole. `rim` traces the crease and the flap's outer edge.
#[derive(Clone, Debug, PartialEq)]
pub struct PageFlipFrame {
    pub still: Vec<Pt>,
    pub hole: Vec<Pt>,
    pub flap: Vec<Pt>,
    pub shadow: Vec<Vec<Pt>>,
    pub rim: Vec<(Pt, Pt)>,
}

/// Peel `edge` by progress `t` in `0..=1`.
///
/// At 0 the corner has just lifted. At 1 it has left past the far side and
/// the outgoing page is gone. The corner travels in a straight line, which
/// is the automatic flip path in StPageFlip.
pub fn page_flip_frame(width: f32, height: f32, edge: PageFlipEdge, t: f32) -> PageFlipFrame {
    let empty_flat = || PageFlipFrame {
        still: rect_poly(width, height),
        hole: Vec::new(),
        flap: Vec::new(),
        shadow: Vec::new(),
        rim: Vec::new(),
    };
    if !(width.is_finite() && height.is_finite()) || width < 1.0 || height < 1.0 {
        return PageFlipFrame {
            still: Vec::new(),
            hole: Vec::new(),
            flap: Vec::new(),
            shadow: Vec::new(),
            rim: Vec::new(),
        };
    }
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (origin, pulled) = grabbed_corner(width, height, edge, t);
    let toward = origin.sub(pulled);
    if toward.len() < 0.5 {
        return empty_flat();
    }
    let mid = Pt::new((origin.x + pulled.x) * 0.5, (origin.y + pulled.y) * 0.5);
    let rect = rect_poly(width, height);
    let still = clip_half_plane(&rect, mid, toward, true);
    let hole = clip_half_plane(&rect, mid, toward, false);
    if polygon_area(&hole) < 1.0 {
        return empty_flat();
    }
    let crease_dir = Pt::new(-toward.y, toward.x);
    let crease_len = crease_dir.len().max(0.001);
    let crease_dir = crease_dir.mul(1.0 / crease_len);
    let flap: Vec<Pt> = hole
        .iter()
        .copied()
        .map(|point| reflect(point, mid, crease_dir))
        .collect();
    let crease = crease_segment(&hole, mid, toward);
    let mut shadow = Vec::new();
    let mut rim = Vec::new();
    if let Some((a, b)) = crease {
        let dir = toward.mul(1.0 / toward.len());
        let span = width.min(height);
        for reach in [
            (span * 0.22).clamp(10.0, 72.0),
            (span * 0.08).clamp(4.0, 28.0),
        ] {
            shadow.push(vec![a, b, b.add(dir.mul(reach)), a.add(dir.mul(reach))]);
        }
        rim.push((a, b));
        if flap.len() >= 2 {
            for index in 0..flap.len() {
                let start = flap[index];
                let end = flap[(index + 1) % flap.len()];
                let middle = Pt::new((start.x + end.x) * 0.5, (start.y + end.y) * 0.5);
                if middle.sub(mid).dot(toward).abs() > 1.0 {
                    rim.push((start, end));
                }
            }
        }
    }
    // The last sample drops the sheet. Crease ink drawn after that sits on
    // the revealed page for one frame, then the transition is removed.
    let sheet_gone = polygon_area(&still) < 1.0;
    let still = if sheet_gone { Vec::new() } else { still };
    let (flap, shadow, rim) = if sheet_gone {
        (Vec::new(), Vec::new(), Vec::new())
    } else {
        (flap, shadow, rim)
    };
    PageFlipFrame {
        still,
        hole,
        flap,
        shadow,
        rim,
    }
}

fn rect_poly(width: f32, height: f32) -> Vec<Pt> {
    vec![
        Pt::new(0.0, 0.0),
        Pt::new(width, 0.0),
        Pt::new(width, height),
        Pt::new(0.0, height),
    ]
}

fn grabbed_corner(width: f32, height: f32, edge: PageFlipEdge, t: f32) -> (Pt, Pt) {
    let margin = (width.min(height) * 0.12)
        .clamp(8.0, 48.0)
        .min(width.min(height) * 0.35);
    let (origin, start, end) = match edge {
        PageFlipEdge::Right => (
            Pt::new(width, height),
            Pt::new(width - margin, height - margin),
            Pt::new(-width, height),
        ),
        PageFlipEdge::Left => (
            Pt::new(0.0, height),
            Pt::new(margin, height - margin),
            Pt::new(width * 2.0, height),
        ),
        PageFlipEdge::Bottom => (
            Pt::new(width, height),
            Pt::new(width - margin, height - margin),
            Pt::new(width, -height),
        ),
        PageFlipEdge::Top => (
            Pt::new(width, 0.0),
            Pt::new(width - margin, margin),
            Pt::new(width, height * 2.0),
        ),
    };
    let pulled = Pt::new(
        start.x + (end.x - start.x) * t,
        start.y + (end.y - start.y) * t,
    );
    (origin, pulled)
}

/// `keep_negative` keeps the side opposite the grabbed corner.
fn clip_half_plane(poly: &[Pt], mid: Pt, toward: Pt, keep_negative: bool) -> Vec<Pt> {
    if poly.is_empty() {
        return Vec::new();
    }
    let inside = |point: Pt| {
        let side = point.sub(mid).dot(toward);
        if keep_negative {
            side <= 0.5
        } else {
            side >= -0.5
        }
    };
    let mut out = Vec::new();
    let mut previous = poly[poly.len() - 1];
    let mut previous_inside = inside(previous);
    for &current in poly {
        let current_inside = inside(current);
        if current_inside {
            if !previous_inside {
                out.push(cross_crease(previous, current, mid, toward));
            }
            out.push(current);
        } else if previous_inside {
            out.push(cross_crease(previous, current, mid, toward));
        }
        previous = current;
        previous_inside = current_inside;
    }
    out
}

fn cross_crease(a: Pt, b: Pt, mid: Pt, toward: Pt) -> Pt {
    let da = a.sub(mid).dot(toward);
    let db = b.sub(mid).dot(toward);
    let denom = da - db;
    let t = if denom.abs() < 1.0e-6 {
        0.5
    } else {
        (da / denom).clamp(0.0, 1.0)
    };
    Pt::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
}

fn reflect(point: Pt, mid: Pt, crease_dir: Pt) -> Pt {
    let offset = point.sub(mid);
    let along = offset.dot(crease_dir);
    let parallel = crease_dir.mul(along);
    let perpendicular = offset.sub(parallel);
    mid.add(parallel).sub(perpendicular)
}

fn crease_segment(hole: &[Pt], mid: Pt, toward: Pt) -> Option<(Pt, Pt)> {
    let mut on_line = Vec::new();
    for point in hole {
        if point.sub(mid).dot(toward).abs() <= 1.0 {
            on_line.push(*point);
        }
    }
    if on_line.len() < 2 {
        return None;
    }
    let mut best = (on_line[0], on_line[1]);
    let mut best_d = best.0.sub(best.1).len();
    for i in 0..on_line.len() {
        for j in (i + 1)..on_line.len() {
            let distance = on_line[i].sub(on_line[j]).len();
            if distance > best_d {
                best = (on_line[i], on_line[j]);
                best_d = distance;
            }
        }
    }
    (best_d > 1.0).then_some(best)
}

fn polygon_area(poly: &[Pt]) -> f32 {
    if poly.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for index in 0..poly.len() {
        let current = poly[index];
        let next = poly[(index + 1) % poly.len()];
        sum += current.x * next.y - next.x * current.y;
    }
    sum.abs() * 0.5
}

/// Ink for the sheet's edge and the shade it casts.
///
/// Both are shades of the paper. The alpha is the strength of the mark.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageCurlCueColors {
    /// Opaque back of the peeled sheet.
    pub verso: Color,
    pub border: Color,
    pub shadow: Color,
}

/// Border and shadow colors for a page lying on `paper`.
///
/// `paper` is linear RGB, the same space as the frame background. That
/// background is the default face's background. The mark keeps the paper's
/// hue and moves toward black or white, whichever contrasts with it.
///
/// A fixed gray disappears on one of the two themes. A full invert is the
/// wrong other choice: around mid-gray it has no contrast, and on a tinted
/// paper it replaces the hue. Light paper darkens. Dark paper lightens.
/// The split is sRGB mid-gray, compared in linear light.
pub fn page_curl_cue_colors(paper: Color) -> PageCurlCueColors {
    const VERSO_MIX: f32 = 0.28;
    const BORDER_MIX: f32 = 0.62;
    const SHADOW_MIX: f32 = 0.78;
    const VERSO_ALPHA: f32 = 1.0;
    const BORDER_ALPHA: f32 = 0.92;
    const SHADOW_ALPHA: f32 = 0.42;

    let channel = |value: f32| {
        if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            1.0
        }
    };
    let paper = Color::new(channel(paper.r), channel(paper.g), channel(paper.b), 1.0);
    let luminance = 0.2126 * paper.r + 0.7152 * paper.g + 0.0722 * paper.b;
    let light = luminance >= srgb_mid_gray_linear();
    let toward = if light { Color::BLACK } else { Color::WHITE };
    PageCurlCueColors {
        verso: mix_rgb(paper, toward, VERSO_MIX, VERSO_ALPHA),
        border: mix_rgb(paper, toward, BORDER_MIX, BORDER_ALPHA),
        shadow: mix_rgb(paper, toward, SHADOW_MIX, SHADOW_ALPHA),
    }
}

/// Linear relative luminance of sRGB 0.5.
fn srgb_mid_gray_linear() -> f32 {
    let encoded = 0.5_f32;
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

fn mix_rgb(from: Color, to: Color, amount: f32, alpha: f32) -> Color {
    let t = amount.clamp(0.0, 1.0);
    Color::new(
        from.r + (to.r - from.r) * t,
        from.g + (to.g - from.g) * t,
        from.b + (to.b - from.b) * t,
        alpha,
    )
}

#[cfg(test)]
#[path = "deform/tests/deform_test.rs"]
mod tests;
