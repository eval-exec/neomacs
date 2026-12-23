use super::*;

#[test]
fn fractional_popup_limit_survives_integer_wayland_round_trip() {
    let limit = PopupSurfaceLimit::new(16_384);
    for scale in [1.0, 1.25, 1.333_333_333_333_333_3, 1.5, 1.75, 2.0, 2.5, 3.0] {
        let logical = f64::from(limit.logical_ceiling(scale)).round();
        assert!(
            (logical * scale).round() <= 16_384.0,
            "scale {scale}: logical {logical} rounded back to {}",
            (logical * scale).round()
        );
    }
    assert_eq!(limit.logical_ceiling(1.5), 10_922.0);
    assert_eq!(limit.logical_ceiling(2.0), 8_192.0);
    // Extreme, zero, negative, tiny, or non-finite scales always yield finite positive ceilings.
    assert_eq!(PopupSurfaceLimit::new(0).logical_ceiling(1.5), 1.0);
    assert_eq!(limit.logical_ceiling(100_000.0), 1.0);
    for invalid in [0.0, -1.5, f64::NAN, f64::INFINITY, 1e-35, f64::MIN_POSITIVE] {
        let ceiling = limit.logical_ceiling(invalid);
        assert!(
            ceiling.is_finite() && ceiling >= 1.0,
            "scale {invalid} -> {ceiling}"
        );
        assert_eq!(ceiling, 16_384.0);
    }
}

#[test]
fn physical_popup_size_stays_valid_and_classifies_clamping() {
    let limit = PopupSurfaceLimit::new(16_384);
    let clamped = limit.clamp_physical(16_385, 39);
    assert!(matches!(clamped, BoundedPopupSurface::Clamped(_)));
    assert_eq!(
        (clamped.extent().width(), clamped.extent().height()),
        (16_384, 39)
    );
    assert_eq!(
        clamped.native_resize_request(1.5, NativeShrinkSpace::FlooredLogical),
        Some(Size::Logical(LogicalSize::new(10_922.0, 26.0)))
    );
    assert_eq!(
        clamped.native_resize_request(1.5, NativeShrinkSpace::PhysicalPixels),
        Some(Size::Physical(PhysicalSize::new(16_384, 39)))
    );

    let zero_and_oversized = PopupSurfaceLimit::new(8_192).clamp_physical(0, 9_000);
    assert!(matches!(
        zero_and_oversized,
        BoundedPopupSurface::Clamped(_)
    ));
    assert_eq!(
        (
            zero_and_oversized.extent().width(),
            zero_and_oversized.extent().height()
        ),
        (1, 8_192)
    );

    // Zero width with height within limit lifts to 1 without requesting a shrink.
    let zero_within = limit.clamp_physical(0, 400);
    assert!(matches!(zero_within, BoundedPopupSurface::WithinLimit(_)));
    assert_eq!(
        (zero_within.extent().width(), zero_within.extent().height()),
        (1, 400)
    );
    assert_eq!(
        zero_within.native_resize_request(1.5, NativeShrinkSpace::FlooredLogical),
        None
    );

    let ok = limit.clamp_physical(800, 400);
    assert!(matches!(ok, BoundedPopupSurface::WithinLimit(_)));
    assert_eq!(
        ok.native_resize_request(1.5, NativeShrinkSpace::FlooredLogical),
        None
    );

    // Degenerate zero limit is lifted to 1x1 rather than panicking.
    let degenerate = PopupSurfaceLimit::new(0).clamp_physical(100, 200);
    assert_eq!(
        (degenerate.extent().width(), degenerate.extent().height()),
        (1, 1)
    );
}

#[test]
fn align_native_popup_surface_shrinks_oversized_window_without_looping() {
    let limit = PopupSurfaceLimit::new(16_384);
    let mut guard = ClampedResizeGuard::default();
    let mut requests = Vec::new();

    // Deferred resize (`None`, e.g. X11/AppKit): requests floored logical size once.
    let first = align_native_popup_surface_in_space(
        limit,
        16_385,
        39,
        1.5,
        NativeShrinkSpace::FlooredLogical,
        &mut guard,
        |size| {
            requests.push(size);
            None
        },
    );
    assert_eq!((first.width(), first.height()), (16_384, 39));
    assert_eq!(
        requests,
        vec![Size::Logical(LogicalSize::new(10_922.0, 26.0))]
    );

    // If the compositor refuses and re-delivers the same oversized size/scale, do not loop.
    let repeated = align_native_popup_surface_in_space(
        limit,
        16_385,
        39,
        1.5,
        NativeShrinkSpace::FlooredLogical,
        &mut guard,
        |size| {
            requests.push(size);
            None
        },
    );
    assert_eq!((repeated.width(), repeated.height()), (16_384, 39));
    assert_eq!(
        requests.len(),
        1,
        "identical oversized size and scale must not re-request resize"
    );

    // A scale change at the same physical size requests the newly aligned logical extent.
    let rescaled = align_native_popup_surface_in_space(
        limit,
        16_385,
        39,
        2.0,
        NativeShrinkSpace::FlooredLogical,
        &mut guard,
        |size| {
            requests.push(size);
            None
        },
    );
    assert_eq!((rescaled.width(), rescaled.height()), (16_384, 39));
    assert_eq!(
        requests.last(),
        Some(&Size::Logical(LogicalSize::new(8_192.0, 19.0)))
    );

    // Once the compositor applies the shrunk size, guard clears and no resize is requested.
    let settled = align_native_popup_surface_in_space(
        limit,
        16_383,
        39,
        1.5,
        NativeShrinkSpace::FlooredLogical,
        &mut guard,
        |size| {
            requests.push(size);
            None
        },
    );
    assert_eq!((settled.width(), settled.height()), (16_383, 39));
    assert_eq!(requests.len(), 2);
    assert_eq!(guard, ClampedResizeGuard::default());
}

#[test]
fn align_native_popup_surface_handles_immediate_still_oversized_and_partial_shrink() {
    let limit = PopupSurfaceLimit::new(16_384);
    let mut guard = ClampedResizeGuard::default();
    let mut requests = Vec::new();

    // Wayland popups return `Some(current_physical_size)` while reposition is async,
    // or a WM can partially shrink to another still-oversized extent (17_000 x 60).
    let partial = align_native_popup_surface_in_space(
        limit,
        18_000,
        60,
        2.0,
        NativeShrinkSpace::FlooredLogical,
        &mut guard,
        |size| {
            requests.push(size);
            Some(PhysicalSize::new(17_000, 60))
        },
    );
    assert_eq!((partial.width(), partial.height()), (16_384, 60));
    assert_eq!(
        requests,
        vec![Size::Logical(LogicalSize::new(8_192.0, 30.0))]
    );

    // Follow-up SurfaceResized(17_000, 60) matches both the updated oversized key
    // and the same shrink target, so it does not re-issue a redundant request.
    let follow_up = align_native_popup_surface_in_space(
        limit,
        17_000,
        60,
        2.0,
        NativeShrinkSpace::FlooredLogical,
        &mut guard,
        |size| {
            requests.push(size);
            Some(PhysicalSize::new(17_000, 60))
        },
    );
    assert_eq!((follow_up.width(), follow_up.height()), (16_384, 60));
    assert_eq!(requests.len(), 1);
}

#[test]
fn align_native_popup_surface_uses_physical_pixels_for_windows_policy() {
    let limit = PopupSurfaceLimit::new(16_384);
    let mut guard = ClampedResizeGuard::default();

    // Windows requests physical pixels directly so a lagging winit scale factor
    // cannot amplify a logical request back above `limit`.
    let applied = align_native_popup_surface_in_space(
        limit,
        18_000,
        40,
        1.0,
        NativeShrinkSpace::PhysicalPixels,
        &mut guard,
        |size| {
            assert_eq!(size, Size::Physical(PhysicalSize::new(16_384, 40)));
            Some(PhysicalSize::new(16_384, 40))
        },
    );
    assert_eq!((applied.width(), applied.height()), (16_384, 40));
    assert_eq!(guard, ClampedResizeGuard::default());
}
