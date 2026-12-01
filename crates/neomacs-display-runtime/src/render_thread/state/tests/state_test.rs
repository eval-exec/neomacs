use super::*;
use neomacs_display_protocol::ImageCacheUsage;

#[test]
fn shared_image_state_publishes_exact_renderer_cache_usage() {
    let state = ImageRenderState::default();

    state.publish_cache_usage(ImageCacheUsage::new(17, 23));

    assert_eq!(state.cached_size_bytes(), 40);
}

#[test]
fn window_position_conversion_matches_logical_and_physical_backends() {
    // AppKit (logical pixel mode) divides physical winit coordinates by scale_factor,
    // including negative coordinates on a secondary display left of primary.
    assert_eq!(
        emacs_pixels_from_window_position_for_logical_mode(500, 380, 2.0, true),
        (250, 190)
    );
    assert_eq!(
        emacs_pixels_from_window_position_for_logical_mode(-2880, 240, 2.0, true),
        (-1440, 120)
    );
    // X11 (physical pixel mode) preserves coordinates unchanged regardless of scale.
    assert_eq!(
        emacs_pixels_from_window_position_for_logical_mode(500, 380, 2.0, false),
        (500, 380)
    );
    assert_eq!(
        emacs_pixels_from_window_position_for_logical_mode(-1920, 120, 2.0, false),
        (-1920, 120)
    );
}
