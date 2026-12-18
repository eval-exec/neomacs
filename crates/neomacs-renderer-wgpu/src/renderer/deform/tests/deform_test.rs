use super::*;
use neomacs_display_protocol::types::Color;

#[test]
fn test_noise2d_deterministic() {
    let a = noise2d(1.0, 2.0);
    let b = noise2d(1.0, 2.0);
    assert_eq!(a, b);
    // Different inputs should give different results (usually)
    let c = noise2d(3.0, 4.0);
    assert_ne!(a, c);
}

#[test]
fn test_noise2d_range() {
    // noise2d returns fract() of (sin(...) * large_number).
    // Rust's fract() preserves sign: (-1.3f32).fract() == -0.3
    // So the output range is (-1, 1), not [0, 1).
    for i in 0..100 {
        for j in 0..100 {
            let val = noise2d(i as f32 * 0.7, j as f32 * 1.3);
            assert!(val > -1.0, "noise2d({}, {}) = {} <= -1", i, j, val);
            assert!(val < 1.0, "noise2d({}, {}) = {} >= 1", i, j, val);
        }
    }
}

#[test]
fn test_smooth_noise2d_deterministic() {
    let a = smooth_noise2d(1.5, 2.7);
    let b = smooth_noise2d(1.5, 2.7);
    assert_eq!(a, b);
}

#[test]
fn test_smooth_noise2d_range() {
    // smooth_noise2d bilinearly interpolates noise2d values which
    // are in (-1, 1) due to Rust's fract() preserving sign.
    // Interpolation keeps the result within the same range.
    for i in 0..50 {
        for j in 0..50 {
            let val = smooth_noise2d(i as f32 * 0.3, j as f32 * 0.3);
            assert!(
                val > -1.0 && val < 1.0,
                "smooth_noise2d out of range: {}",
                val
            );
        }
    }
}

#[test]
fn test_wobbly_deform_at_full_progress() {
    // At eased_t=1.0, damping=0, so deformation should be zero
    let (x, y) = wobbly_deform(5, 10, 0.5, 1.0, 1.0, 20.0);
    assert!(
        x.abs() < 0.001,
        "Wobbly x should be ~0 at full progress, got {}",
        x
    );
    assert_eq!(y, 0.0);
}

#[test]
fn test_wobbly_deform_scroll_direction() {
    // Different scroll directions should produce different deformations
    let (x_down, _) = wobbly_deform(2, 10, 0.3, 0.5, 1.0, 20.0);
    let (x_up, _) = wobbly_deform(2, 10, 0.3, 0.5, -1.0, 20.0);
    // strip_t differs based on direction, so x offsets should differ
    assert_ne!(x_down, x_up);
}

#[test]
fn test_liquid_deform_at_full_progress() {
    // At eased_t=1.0, damping=0, so liquid should be zero
    let (x, y) = liquid_deform(2, 10, 0.5, 1.0, 1.0, 30.0);
    assert!(
        x.abs() < 0.001,
        "Liquid x should be ~0 at full progress, got {}",
        x
    );
    assert!(
        y.abs() < 0.001,
        "Liquid y should be ~0 at full progress, got {}",
        y
    );
}

fn contains(poly: &[Pt], point: Pt) -> bool {
    if poly.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut previous = poly.len() - 1;
    for current in 0..poly.len() {
        let a = poly[previous];
        let b = poly[current];
        let crosses = (a.y > point.y) != (b.y > point.y);
        if crosses {
            let x = (b.x - a.x) * (point.y - a.y) / (b.y - a.y) + a.x;
            if point.x < x {
                inside = !inside;
            }
        }
        previous = current;
    }
    inside
}

#[test]
fn test_page_curl_cue_colors_darken_white_paper() {
    let paper = Color::WHITE;
    let colors = page_curl_cue_colors(paper);
    assert!(
        colors.border.r < paper.r - 0.2,
        "white paper should darken, got {}",
        colors.border.r
    );
    assert!(colors.border.r > 0.2, "the shift is not a full invert");
    assert!(colors.verso.r > colors.border.r);
    assert!(colors.verso.a > colors.border.a);
    assert!(colors.shadow.r < colors.border.r);
    assert!(colors.border.a > colors.shadow.a);
    assert!(colors.shadow.a > 0.0);
    assert_eq!(colors.border.r, colors.border.g);
    assert_eq!(colors.border.g, colors.border.b);
    assert_eq!(colors.shadow.r, colors.shadow.g);
    assert_eq!(colors.shadow.g, colors.shadow.b);
}

#[test]
fn test_page_curl_cue_colors_lighten_dark_paper() {
    let paper = Color::rgb(0.02, 0.02, 0.03);
    let colors = page_curl_cue_colors(paper);
    assert!(colors.border.r > paper.r + 0.2);
    assert!(
        colors.border.b > colors.border.r,
        "a slightly blue paper stays blue, got {:?}",
        colors.border
    );
    assert!(colors.shadow.r > colors.border.r);
    assert!(colors.border.a > colors.shadow.a);
}

#[test]
fn test_page_curl_cue_colors_keep_a_light_tint() {
    let paper = Color::rgb(0.2, 0.45, 0.85);
    let colors = page_curl_cue_colors(paper);
    assert!(colors.border.b > colors.border.g);
    assert!(colors.border.g > colors.border.r);
    assert!(colors.border.b < paper.b);
    assert!(colors.border.r < paper.r);
    assert!(colors.shadow.b < colors.border.b);
}

#[test]
fn test_page_curl_cue_colors_treat_non_finite_as_white() {
    let colors = page_curl_cue_colors(Color::new(f32::NAN, 1.0, 1.0, 1.0));
    assert!(colors.border.r.is_finite());
    assert!(colors.border.g.is_finite());
    assert!(colors.border.b.is_finite());
    assert!(colors.shadow.r.is_finite());
    assert!(colors.border.r < 1.0);
}

#[test]
fn test_page_flip_starts_as_a_corner_peel() {
    // The occlusion sample used by the page-curl GPU test: local (62, 48)
    // inside an 80×96 page. The lifted corner must not uncover it.
    let frame = page_flip_frame(80.0, 96.0, PageFlipEdge::Right, 0.0);
    let center = Pt::new(40.0, 48.0);
    let sample = Pt::new(62.0, 48.0);
    assert!(contains(&frame.still, center));
    assert!(contains(&frame.still, sample));
    assert!(!contains(&frame.hole, center));
    assert!(contains(&frame.hole, Pt::new(78.0, 94.0)));
    assert!(frame.flap.len() >= 3);
    assert!(!frame.shadow.is_empty());
    assert!(!frame.rim.is_empty());
}

#[test]
fn test_page_flip_ends_with_the_old_page_gone() {
    let center = Pt::new(100.0, 150.0);
    for edge in [
        PageFlipEdge::Right,
        PageFlipEdge::Left,
        PageFlipEdge::Top,
        PageFlipEdge::Bottom,
    ] {
        let frame = page_flip_frame(200.0, 300.0, edge, 1.0);
        assert!(
            frame.still.is_empty() && frame.flap.is_empty(),
            "{edge:?} still leaves paper"
        );
        assert!(
            frame.shadow.is_empty() && frame.rim.is_empty(),
            "{edge:?} still leaves crease ink"
        );
        assert!(contains(&frame.hole, center), "{edge:?}");
    }
}

#[test]
fn test_page_flip_left_edge_peels_the_left_corner() {
    let frame = page_flip_frame(200.0, 300.0, PageFlipEdge::Left, 0.0);
    assert!(contains(&frame.hole, Pt::new(2.0, 298.0)));
    assert!(contains(&frame.still, Pt::new(150.0, 40.0)));
}

#[test]
fn test_page_flip_bottom_edge_peels_upward() {
    let frame = page_flip_frame(200.0, 300.0, PageFlipEdge::Bottom, 0.35);
    assert!(contains(&frame.hole, Pt::new(190.0, 290.0)));
    assert!(contains(&frame.still, Pt::new(20.0, 20.0)));
    assert!(frame.flap.len() >= 3);
}
