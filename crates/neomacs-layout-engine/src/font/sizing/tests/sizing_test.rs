use super::{
    FontSizing, FrameFontOpening, FrameFontScalePolicy, FrameFontScaleSource, GraphicFontSizePx,
    LogicalFontScale, OpeningPx, font_pixel_size_from_points, points_to_layout_pixels,
    resolve_frame_font_scale,
};
use neomacs_display_protocol::{
    DisplayHeightGeometry, DisplayObservation, Dpi, X11DisplayObservation, XServerKind,
};
use neovm_core::emacs_core::display_host::{
    FontOpeningSize, FrameFontSize, NonPositivePixelSize, PositiveFontScalar,
};

/// The exact pixel size of an opening that must not be left to the driver.
trait ExactPx {
    fn get(self) -> u32;
}

impl ExactPx for OpeningPx {
    fn get(self) -> u32 {
        match self {
            OpeningPx::Exact(pixels) => pixels.get(),
            OpeningPx::DriverChosen(size) => panic!("expected an exact size, got {size:?}"),
        }
    }
}

#[test]
fn font_info_point_size_uses_gnu_integer_dpi_but_unsized_names_do_not() {
    // GNU font.c font_pixel_size truncates FRAME_RES to int before the
    // POINT_TO_PIXEL conversion; font_open_for_lface's default does not.
    let sizing = FontSizing::for_layout_dpi(99.9);
    assert_eq!(
        sizing
            .font_opening_size(FontOpeningSize::Points {
                size: PositiveFontScalar::new(12.0).unwrap(),
                dpi: None,
            })
            .get(),
        16,
    );
    assert_eq!(
        sizing
            .font_opening_size(FontOpeningSize::NamedDefault {
                frame_fontsize: None
            })
            .get(),
        17,
    );
    assert_eq!(
        FontSizing::for_layout_dpi(95.9)
            .font_opening_size(FontOpeningSize::Points {
                size: PositiveFontScalar::new(20.0).unwrap(),
                dpi: None,
            })
            .get(),
        26,
    );
}

#[test]
fn font_info_explicit_dpi_and_pixels_override_display_dpi() {
    for sizing in [FontSizing::gnu_cocoa(), FontSizing::for_layout_dpi(99.9)] {
        assert_eq!(
            sizing
                .font_opening_size(FontOpeningSize::Points {
                    size: PositiveFontScalar::new(7.0).unwrap(),
                    dpi: std::num::NonZeroU32::new(144),
                })
                .get(),
            14,
        );
        assert_eq!(
            sizing
                .font_opening_size(FontOpeningSize::Pixels(
                    std::num::NonZeroU32::new(9).unwrap()
                ))
                .get(),
            9,
        );
        let zero = FontOpeningSize::DriverChosen(NonPositivePixelSize::ZERO);
        assert_eq!(
            sizing.font_opening_size(zero),
            OpeningPx::DriverChosen(NonPositivePixelSize::ZERO)
        );
    }
}

#[test]
fn font_info_unsized_name_uses_native_default_policy() {
    let request = FontOpeningSize::NamedDefault {
        frame_fontsize: PositiveFontScalar::new(14.0),
    };
    assert_eq!(FontSizing::gnu_cocoa().font_opening_size(request).get(), 14);
    assert_eq!(
        FontSizing::windows_dip().font_opening_size(request).get(),
        16
    );
    assert_eq!(FontSizing::wayland().font_opening_size(request).get(), 16);
    // An NS frame's `fontsize` defaults to 0, so GNU hands the driver size
    // 0 and CoreText, not this policy, picks the size (GH #981).
    let unsized_name = FontOpeningSize::NamedDefault {
        frame_fontsize: None,
    };
    assert_eq!(
        FontSizing::gnu_cocoa().font_opening_size(unsized_name),
        OpeningPx::DriverChosen(NonPositivePixelSize::ZERO),
    );
    // Other frontends open an unsized name at 12 points (`font_open_by_spec`).
    assert_eq!(
        FontSizing::windows_dip()
            .font_opening_size(unsized_name)
            .get(),
        16
    );
}

#[test]
fn point_sizes_that_round_to_zero_reach_the_driver() {
    // GNU POINT_TO_PIXEL rounds 0.1pt to 0, which the driver interprets.
    let tiny = FontOpeningSize::Points {
        size: PositiveFontScalar::new(0.1).unwrap(),
        dpi: std::num::NonZeroU32::new(96),
    };
    assert_eq!(
        FontSizing::gnu_x11_fallback().font_opening_size(tiny),
        OpeningPx::DriverChosen(NonPositivePixelSize::ZERO)
    );
}

fn x11_observation(
    server: XServerKind,
    xft_dpi: Option<f32>,
    geometry: Option<(u32, u32)>,
) -> DisplayObservation {
    DisplayObservation::X11(X11DisplayObservation::new(
        server,
        xft_dpi.map(|dpi| Dpi::new(dpi).expect("valid test DPI")),
        geometry.map(|(height_px, height_mm)| {
            DisplayHeightGeometry::new(height_px, height_mm).expect("valid test geometry")
        }),
    ))
}

#[test]
fn cocoa_points_are_cocoa_logical_units() {
    let sizing = FontSizing::new(LogicalFontScale::GnuCocoaPoint);

    assert_eq!(sizing.face_height_to_layout_pixels(100), 10.0);
    assert_eq!(sizing.face_height_to_layout_pixels(120), 12.0);
    assert_eq!(sizing.layout_dpi(), 72.27);
}

#[test]
fn platform_point_rules_are_explicit_and_distinct() {
    let cocoa = FontSizing::new(LogicalFontScale::GnuCocoaPoint);
    let windows = FontSizing::new(LogicalFontScale::WindowsDip);
    let x11 = FontSizing::new(LogicalFontScale::X11 {
        effective_dpi: 100.0,
    });

    assert_eq!(cocoa.face_height_to_layout_pixels(100), 10.0);
    assert_eq!(windows.face_height_to_layout_pixels(100), 13.0);
    assert_eq!(x11.face_height_to_layout_pixels(100), 14.0);
}

#[test]
fn point_conversion_uses_gnu_printer_points() {
    assert_eq!(points_to_layout_pixels(22.0, 100.0), 30.0);
}

#[test]
fn windows_dip_96_dpi_open_font_and_default_point_conversions_match_gnu() {
    let windows = FontSizing::windows_dip();
    // GNU w32_default_font_parameter ("Courier New-10") at LOGPIXELSY=96:
    // POINT_TO_PIXEL(10.0, 96) = trunc(10 * 96 / 72.27 + 0.5) = 13 px,
    // default :height = PIXEL_TO_POINT(13 * 10, 96) = 98 tenths.
    assert_eq!(
        windows
            .font_size_px_for_request(FrameFontSize::points(10.0).unwrap())
            .unwrap()
            .get(),
        13.0
    );
    assert_eq!(windows.face_height_tenths_for_layout_pixels(13), 98);
    assert_eq!(windows.face_height_to_layout_pixels(98), 13.0);
    // 9 pt at 96 DPI -> 12 px (lisp/w32-vars.el "9" -> -12-, "10" -> -13-).
    assert_eq!(
        windows
            .font_size_px_for_request(FrameFontSize::points(9.0).unwrap())
            .unwrap()
            .get(),
        12.0
    );
    // GNU Fopen_font (src/font.c:5257) uses PT_PER_INCH=72.27:
    // 9.4 * 96 / 72.27 + 0.5 = 12.986 -> 12 px (72.0 would wrongly give 13).
    assert_eq!(windows.open_font_point_pixels(9.4), Some(12));
    assert_eq!(windows.open_font_point_pixels(10.0), Some(13));
    assert_eq!(windows.open_font_point_pixels(9.0), Some(12));
    assert_eq!(windows.open_font_point_pixels(-5.0), Some(-6));
    assert_eq!(windows.open_font_point_pixels(0.1), Some(0));
    assert_eq!(windows.open_font_point_pixels(f64::NAN), None);
}

#[test]
fn open_font_point_pixels_keeps_fractional_frame_res_like_gnu() {
    // At 800 px / 212 mm = 95.84906 DPI:
    // - GNU Fopen_font (src/font.c:5257) uses floating-point FRAME_RES(f):
    //   trunc(20.0 * 95.84906 / 72.27 + 0.5) = 27.
    // - GNU font_pixel_size (src/font.c:359) truncates FRAME_RES(f) to int 95:
    //   round(20.0 * 95.0 / 72.27) = 26.
    let fractional = FontSizing::for_layout_dpi(800.0 * 25.4 / 212.0);
    assert_eq!(fractional.open_font_point_pixels(20.0), Some(27));
    assert_eq!(
        fractional
            .font_opening_size(FontOpeningSize::Points {
                size: PositiveFontScalar::new(20.0).unwrap(),
                dpi: None,
            })
            .get(),
        26,
    );
    // GNU NS FRAME_RES(f) == PT_PER_INCH == 72.27 -> 1:1 point-to-pixel.
    assert_eq!(
        FontSizing::gnu_cocoa().open_font_point_pixels(12.0),
        Some(12)
    );
}

#[test]
fn fontset_float_size_uses_font_pixel_size_not_open_font() {
    // GNU font_pixel_size (src/font.c) truncates dpi to int, then
    // POINT_TO_PIXEL (src/font.h, PT_PER_INCH 72.27) truncates toward zero
    // after +0.5. 9pt at 96 dpi is 12; the same points at 96.9 dpi stay 12
    // because the dpi is stored in an int first. This helper returns None for
    // a non-positive result. A true zero opens at 1 px in
    // `fontset_entry_open_size`, via `font_open_entity`, not here.
    assert_eq!(font_pixel_size_from_points(9.0, 96.0), Some(12));
    assert_eq!(font_pixel_size_from_points(9.0, 96.9), Some(12));
    assert_eq!(font_pixel_size_from_points(0.0, 96.0), None);
    assert_eq!(font_pixel_size_from_points(9.0, 0.0), None);
    assert_eq!(font_pixel_size_from_points(-1.0, 96.0), None);
}

#[test]
fn pixel_font_requests_keep_the_same_logical_size_on_every_frontend() {
    let requested = FrameFontSize::pixels(15).expect("positive pixel size");

    for sizing in [
        FontSizing::new(LogicalFontScale::GnuCocoaPoint),
        FontSizing::new(LogicalFontScale::WindowsDip),
        FontSizing::new(LogicalFontScale::WaylandLogical),
        FontSizing::new(LogicalFontScale::X11 {
            effective_dpi: 100.0,
        }),
    ] {
        assert_eq!(
            sizing
                .font_size_px_for_request(requested)
                .expect("pixel request remains representable")
                .get(),
            15.0
        );
    }
}

#[test]
fn point_font_requests_follow_each_frontends_logical_dpi() {
    let requested = FrameFontSize::points(15.0).expect("representable point size");

    for (sizing, expected_pixels) in [
        (FontSizing::new(LogicalFontScale::GnuCocoaPoint), 15.0),
        (FontSizing::new(LogicalFontScale::WindowsDip), 20.0),
        (FontSizing::new(LogicalFontScale::WaylandLogical), 20.0),
        (
            FontSizing::new(LogicalFontScale::X11 {
                effective_dpi: 100.0,
            }),
            21.0,
        ),
    ] {
        assert_eq!(
            sizing
                .font_size_px_for_request(requested)
                .expect("point request remains representable")
                .get(),
            expected_pixels
        );
    }
}

#[test]
fn request_conversion_rejects_zero_or_infinite_logical_pixels() {
    let cocoa = FontSizing::new(LogicalFontScale::GnuCocoaPoint);
    let subpixel_point = FrameFontSize::points(0.1).expect("representable point selector");
    let overflowing_relative =
        FrameFontSize::relative(1.0e300).expect("finite positive relative selector");

    assert_eq!(cocoa.font_size_px_for_request(subpixel_point), None);
    assert_eq!(cocoa.font_size_px_for_request(overflowing_relative), None);
}

#[test]
fn realized_pixels_round_trip_through_frame_specific_face_heights() {
    for (sizing, expected_height_tenths) in [
        (FontSizing::new(LogicalFontScale::GnuCocoaPoint), 150),
        (FontSizing::new(LogicalFontScale::WindowsDip), 113),
        (FontSizing::new(LogicalFontScale::WaylandLogical), 113),
        (
            FontSizing::new(LogicalFontScale::X11 {
                effective_dpi: 100.0,
            }),
            108,
        ),
    ] {
        let height_tenths = sizing.face_height_tenths_for_layout_pixels(15);
        assert_eq!(height_tenths, expected_height_tenths);
        assert_eq!(sizing.face_height_to_layout_pixels(height_tenths), 15.0);
    }
}

#[test]
fn automatic_xorg_resolution_preserves_gnu_geometry_without_a_plausibility_clamp() {
    let profile = resolve_frame_font_scale(
        x11_observation(XServerKind::Xorg, None, Some((1080, 800))),
        FrameFontScalePolicy::Automatic,
    );

    assert!((profile.font_sizing().layout_dpi() - 34.29).abs() < 0.01);
    assert_eq!(profile.source(), FrameFontScaleSource::X11Geometry);
}

#[test]
fn automatic_xwayland_resolution_uses_logical_dpi_instead_of_physical_geometry() {
    let profile = resolve_frame_font_scale(
        x11_observation(XServerKind::Xwayland, None, Some((1080, 800))),
        FrameFontScalePolicy::Automatic,
    );

    assert_eq!(profile.font_sizing().layout_dpi(), 96.0);
    assert_eq!(
        profile.source(),
        FrameFontScaleSource::XwaylandLogicalFallback
    );
}

#[test]
fn explicit_xft_resource_remains_authoritative_on_xwayland() {
    let profile = resolve_frame_font_scale(
        x11_observation(XServerKind::Xwayland, Some(144.0), Some((1080, 800))),
        FrameFontScalePolicy::Automatic,
    );

    assert_eq!(profile.font_sizing().layout_dpi(), 144.0);
    assert_eq!(profile.source(), FrameFontScaleSource::XftResource);
}

#[test]
fn strict_gnu_policy_can_retain_xwayland_geometry_semantics() {
    let profile = resolve_frame_font_scale(
        x11_observation(XServerKind::Xwayland, None, Some((1080, 800))),
        FrameFontScalePolicy::StrictGnu,
    );

    assert!((profile.font_sizing().layout_dpi() - 34.29).abs() < 0.01);
    assert_eq!(profile.source(), FrameFontScaleSource::X11Geometry);
}

#[test]
fn explicit_policy_is_validated_and_overrides_display_observations() {
    let explicit = Dpi::new(120.0).expect("valid explicit DPI");
    let profile = resolve_frame_font_scale(
        x11_observation(XServerKind::Xwayland, Some(144.0), Some((1080, 800))),
        FrameFontScalePolicy::Explicit(explicit),
    );

    assert_eq!(profile.font_sizing().layout_dpi(), 120.0);
    assert_eq!(profile.source(), FrameFontScaleSource::ExplicitPolicy);
}

#[test]
fn missing_x11_geometry_preserves_gnu_100_dpi_fallback() {
    let profile = resolve_frame_font_scale(
        x11_observation(XServerKind::Xorg, None, None),
        FrameFontScalePolicy::Automatic,
    );

    assert_eq!(profile.font_sizing().layout_dpi(), 100.0);
    assert_eq!(profile.source(), FrameFontScaleSource::GnuX11Fallback);
}

#[test]
fn pre_window_observations_resolve_only_logical_font_scale() {
    let profile =
        resolve_frame_font_scale(DisplayObservation::Wayland, FrameFontScalePolicy::Automatic);

    assert_eq!(profile.font_sizing().layout_dpi(), 96.0);
    assert_eq!(profile.source(), FrameFontScaleSource::PlatformLogical);
}

#[test]
fn wayland_desktop_text_dpi_scales_point_fonts() {
    for (dpi, expected_pixels) in [(96.0, 16.0), (144.0, 24.0), (192.0, 32.0)] {
        let profile = resolve_frame_font_scale(
            DisplayObservation::WaylandWithTextDpi(Dpi::new(dpi).unwrap()),
            FrameFontScalePolicy::Automatic,
        );
        let sizing = profile.font_sizing();
        assert_eq!(profile.source(), FrameFontScaleSource::DesktopTextSettings);
        assert_eq!(sizing.layout_dpi(), dpi);
        assert_eq!(sizing.face_height_to_layout_pixels(120), expected_pixels);
        assert_eq!(
            sizing
                .font_size_px_for_request(FrameFontSize::points(12.0).unwrap())
                .unwrap()
                .get(),
            expected_pixels
        );
    }
}

#[test]
fn wayland_desktop_text_dpi_preserves_explicit_pixel_fonts() {
    for dpi in [48.0, 96.0, 144.0, 192.0] {
        let profile = resolve_frame_font_scale(
            DisplayObservation::WaylandWithTextDpi(Dpi::new(dpi).unwrap()),
            FrameFontScalePolicy::Automatic,
        );
        let sizing = profile.font_sizing();
        assert_eq!(
            sizing
                .font_size_px_for_request(FrameFontSize::pixels(16).unwrap())
                .unwrap()
                .get(),
            16.0
        );
        assert_eq!(
            sizing
                .font_opening_size(FontOpeningSize::Pixels(
                    std::num::NonZeroU32::new(16).unwrap()
                ))
                .get(),
            16
        );
    }
}

#[test]
fn explicit_font_dpi_policy_overrides_wayland_desktop_settings() {
    let profile = resolve_frame_font_scale(
        DisplayObservation::WaylandWithTextDpi(Dpi::new(192.0).unwrap()),
        FrameFontScalePolicy::Explicit(Dpi::new(120.0).unwrap()),
    );
    assert_eq!(profile.source(), FrameFontScaleSource::ExplicitPolicy);
    assert_eq!(profile.font_sizing().layout_dpi(), 120.0);
    assert_eq!(
        profile.font_sizing().face_height_to_layout_pixels(120),
        20.0
    );
}

#[test]
fn cocoa_font_specification_opening_distinguishes_driver_chosen_and_fontsize() {
    let cocoa = FontSizing::gnu_cocoa();

    // Unsized spec with no `fontsize`: CoreText chooses the default size (0).
    assert_eq!(
        cocoa.font_specification_opening(FrameFontSize::Default, None),
        Some(FrameFontOpening::DriverChosen(NonPositivePixelSize::ZERO))
    );

    // Unsized spec with positive `fontsize`: opens at that logical point size.
    assert_eq!(
        cocoa.font_specification_opening(FrameFontSize::Default, PositiveFontScalar::new(17.0)),
        Some(FrameFontOpening::Sized(
            GraphicFontSizePx::new(17.0).unwrap()
        ))
    );

    // Fractional `fontsize` values below 0.5 round to 0 and preserve driver-chosen
    // opening; 0.5 rounds to 1 pt (matching GNU `POINT_TO_PIXEL` on 72.27 DPI).
    assert_eq!(
        cocoa.font_specification_opening(FrameFontSize::Default, PositiveFontScalar::new(0.1)),
        Some(FrameFontOpening::DriverChosen(NonPositivePixelSize::ZERO))
    );
    assert_eq!(
        cocoa.font_specification_opening(FrameFontSize::Default, PositiveFontScalar::new(0.49)),
        Some(FrameFontOpening::DriverChosen(NonPositivePixelSize::ZERO))
    );
    assert_eq!(
        cocoa.font_specification_opening(FrameFontSize::Default, PositiveFontScalar::new(0.5)),
        Some(FrameFontOpening::Sized(
            GraphicFontSizePx::new(1.0).unwrap()
        ))
    );
    assert_eq!(
        cocoa.font_opening_size(FontOpeningSize::NamedDefault {
            frame_fontsize: PositiveFontScalar::new(0.49),
        }),
        OpeningPx::DriverChosen(NonPositivePixelSize::ZERO)
    );
    assert_eq!(
        cocoa
            .font_opening_size(FontOpeningSize::NamedDefault {
                frame_fontsize: PositiveFontScalar::new(0.5),
            })
            .get(),
        1
    );

    // Overflowing `fontsize` is rejected cleanly rather than saturating.
    assert_eq!(
        cocoa.font_specification_opening(FrameFontSize::Default, PositiveFontScalar::new(1.0e300)),
        None
    );

    // Explicit sizes override `fontsize`.
    assert_eq!(
        cocoa.font_specification_opening(
            FrameFontSize::points(14.0).unwrap(),
            PositiveFontScalar::new(17.0),
        ),
        Some(FrameFontOpening::Sized(
            GraphicFontSizePx::new(14.0).unwrap()
        ))
    );
}

#[test]
fn non_cocoa_font_specification_opening_ignores_frame_fontsize() {
    let fontsize = PositiveFontScalar::new(17.0);
    for (sizing, expected_px) in [
        (FontSizing::windows_dip(), 13.0),
        (FontSizing::wayland(), 13.0),
        (
            FontSizing::new(LogicalFontScale::X11 {
                effective_dpi: 100.0,
            }),
            14.0,
        ),
    ] {
        assert_eq!(
            sizing.font_specification_opening(FrameFontSize::Default, fontsize),
            Some(FrameFontOpening::Sized(
                GraphicFontSizePx::new(expected_px).unwrap()
            ))
        );
    }
}
