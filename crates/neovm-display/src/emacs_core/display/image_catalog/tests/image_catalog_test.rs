use super::{ImageDefaultScale, ImageScaleEnvironment, ImageScalePolicy};
use neomacs_display_protocol::{ImageLayoutExtent, ImageNativeExtent};

#[test]
fn auto_scale_uses_logical_column_width_on_fractional_hidpi() {
    // Frame column width is 7 logical px (<= 10), so GNU `image_compute_scale`
    // resolves to 1.0 in logical layout space while `device_scale` (1.75)
    // rasterizes the GPU texture at physical resolution (`ceil(24 * 1.75) = 42`).
    let environment = ImageScaleEnvironment::new(7.2, 1.75, ImageDefaultScale::Auto);

    let realization = environment.resolve(ImageScalePolicy::Default);

    assert_eq!(realization.layout_scale(), 1.0);
    assert_eq!(realization.device_scale(), 1.75);
    assert_eq!(
        realization
            .layout_extent(ImageNativeExtent::new(24, 24))
            .width(),
        24
    );
    assert_eq!(
        realization
            .raster_extent(ImageLayoutExtent::new(24, 24))
            .width(),
        42
    );
}

#[test]
fn auto_scale_truncates_logical_column_width_like_frame_char_width() {
    // `frame-char-width` truncates 10.8 -> 10 (<= 10 -> 1.0) and 11.2 -> 11 (> 10 -> 1.1).
    let at_ten = ImageScaleEnvironment::new(10.8, 1.75, ImageDefaultScale::Auto)
        .resolve(ImageScalePolicy::Default);
    assert_eq!(at_ten.layout_scale(), 1.0);

    let at_eleven = ImageScaleEnvironment::new(11.2, 1.75, ImageDefaultScale::Auto)
        .resolve(ImageScalePolicy::Default);
    assert!((at_eleven.layout_scale() - 1.1).abs() < 1e-6);
}

#[test]
fn auto_scale_is_identity_at_one_x_when_the_column_is_under_ten_pixels() {
    let environment = ImageScaleEnvironment::new(7.2, 1.0, ImageDefaultScale::Auto);

    let realization = environment.resolve(ImageScalePolicy::Default);

    assert_eq!(
        realization
            .layout_extent(ImageNativeExtent::new(24, 24))
            .width(),
        24
    );
    assert_eq!(
        realization
            .raster_extent(ImageLayoutExtent::new(24, 24))
            .width(),
        24
    );
}

#[test]
fn explicit_image_scale_does_not_consult_the_default_policy() {
    let environment = ImageScaleEnvironment::new(
        7.2,
        1.75,
        ImageDefaultScale::Explicit(2.0.try_into().expect("valid scale")),
    );

    let realization = environment.resolve(ImageScalePolicy::Explicit(
        0.5.try_into().expect("valid scale"),
    ));

    assert_eq!(
        realization
            .layout_extent(ImageNativeExtent::new(24, 24))
            .width(),
        12
    );
    assert_eq!(
        realization
            .raster_extent(ImageLayoutExtent::new(12, 12))
            .width(),
        21
    );
}

#[test]
fn retina_docview_default_scale_matches_logical_layout_and_keeps_2x_raster() {
    // Issue #1084: 2x macOS Retina with 7px logical `frame-char-width`,
    // `image-scaling-factor = 'auto`, 3400x4400 DocView PNG with `:width 400`.
    let environment = ImageScaleEnvironment::new(7.0, 2.0, ImageDefaultScale::Auto);
    let realization = environment.resolve(ImageScalePolicy::Default);
    let spec = neomacs_display_protocol::ImageSizeSpec::new(
        neomacs_display_protocol::AxisSize::Exact(400),
        neomacs_display_protocol::AxisSize::Native,
    );
    let geometry = realization.resolve_geometry(
        spec,
        neomacs_display_protocol::ImageNativeExtent::new(3400, 4400),
        neomacs_display_protocol::ImageRotation::None,
    );

    assert_eq!(realization.layout_scale(), 1.0);
    assert_eq!(realization.device_scale(), 2.0);
    assert_eq!(geometry.layout().dimensions(), (400, 518));
    assert_eq!(geometry.raster().dimensions(), (800, 1036));
}

#[test]
fn explicit_image_scaling_factor_is_not_divided_by_device_scale_on_hidpi() {
    let environment = ImageScaleEnvironment::new(
        7.0,
        2.0,
        ImageDefaultScale::Explicit(1.5.try_into().expect("valid scale")),
    );
    let realization = environment.resolve(ImageScalePolicy::Default);
    let spec = neomacs_display_protocol::ImageSizeSpec::new(
        neomacs_display_protocol::AxisSize::Exact(400),
        neomacs_display_protocol::AxisSize::Native,
    );
    let geometry = realization.resolve_geometry(
        spec,
        neomacs_display_protocol::ImageNativeExtent::new(3400, 4400),
        neomacs_display_protocol::ImageRotation::None,
    );

    assert_eq!(realization.layout_scale(), 1.5);
    assert_eq!(geometry.layout().dimensions(), (600, 777));
    assert_eq!(geometry.raster().dimensions(), (1200, 1554));
}

#[test]
fn auto_scale_scales_by_logical_column_width_above_ten_regardless_of_device_scale() {
    // GNU `image_compute_scale` (`src/image.c:2715-2716`):
    // `FRAME_COLUMN_WIDTH (f) > 10 ? FRAME_COLUMN_WIDTH (f) / 10.0f : 1`.
    let environment = ImageScaleEnvironment::new(14.0, 2.0, ImageDefaultScale::Auto);
    let realization = environment.resolve(ImageScalePolicy::Default);
    let spec = neomacs_display_protocol::ImageSizeSpec::new(
        neomacs_display_protocol::AxisSize::Exact(400),
        neomacs_display_protocol::AxisSize::Native,
    );
    let geometry = realization.resolve_geometry(
        spec,
        neomacs_display_protocol::ImageNativeExtent::new(3400, 4400),
        neomacs_display_protocol::ImageRotation::None,
    );

    assert!((realization.layout_scale() - 1.4).abs() < 1e-6);
    assert_eq!(geometry.layout().dimensions(), (560, 725));
    assert_eq!(geometry.raster().dimensions(), (1120, 1450));
}
