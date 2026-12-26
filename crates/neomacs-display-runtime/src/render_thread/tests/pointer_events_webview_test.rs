use super::*;

/// Where a pointer at surface `(x, y)` lands while nothing is moving.
///
/// A settled projection is the identity, so a fixture built with this
/// reads exactly as it did when this hit test took two `f32`s — and,
/// unlike two `f32`s, it had to come from a projection to exist.
fn settled_frame_point(x: f32, y: f32) -> PresentationFramePoint {
    neomacs_display_protocol::InteractionProjection::settled(
        neomacs_display_protocol::PresentationId::new(1),
    )
    .map(
        neomacs_display_protocol::GeometryPoint::<
            neomacs_display_protocol::RootSurfaceSpace,
            neomacs_display_protocol::LogicalPixels,
        >::from_px(x, y)
        .expect("a fixture's coordinates are finite"),
    )
    .expect("the identity of a finite point stays representable")
}

fn presentation(
    x: f32,
    y: f32,
    content: neomacs_display_protocol::XwidgetContentExtent,
    advance: f32,
) -> neomacs_display_protocol::XwidgetPresentationGeometry<neomacs_display_protocol::FrameSpace> {
    neomacs_display_protocol::XwidgetPresentationGeometry::new(
        neomacs_display_protocol::GeometryPoint::<
            neomacs_display_protocol::FrameSpace,
            neomacs_display_protocol::LogicalPixels,
        >::from_px(x, y)
        .expect("valid origin"),
        content,
        neomacs_display_protocol::XwidgetLayoutAdvance::new(neomacs_display_protocol::Px(advance))
            .expect("valid advance"),
        None,
    )
}

#[test]
fn hit_testing_keeps_xwidget_and_webview_identities_distinct() {
    let mut glyphs = neomacs_display_protocol::FrameGlyphBuffer::new();
    let content =
        neomacs_display_protocol::XwidgetContentExtent::new(320.0, 200.0).expect("extent");
    glyphs.add_xwidget(
        neomacs_display_protocol::XwidgetId::new(7),
        neomacs_display_protocol::WebViewId::new(91),
        presentation(10.0, 20.0, content, 320.0),
    );

    assert_eq!(
        webview_glyph_hit_test(&glyphs.glyphs, settled_frame_point(42.5, 75.0)),
        Some(WebViewPointerHit {
            view: neomacs_display_protocol::WebViewId::new(91),
            position: WebContentPoint::new(32.5, 55.0),
        })
    );
}

#[test]
fn hit_testing_rejects_the_clipped_part_of_an_xwidget() {
    let mut glyphs = neomacs_display_protocol::FrameGlyphBuffer::new();
    glyphs.set_draw_context(
        neomacs_display_protocol::DisplayWindowId::new(1),
        neomacs_display_protocol::GlyphRowRole::Text,
        Some(neomacs_display_protocol::Rect::new(20.0, 30.0, 50.0, 40.0)),
    );
    let content = neomacs_display_protocol::XwidgetContentExtent::new(100.0, 80.0).expect("extent");
    glyphs.add_xwidget(
        neomacs_display_protocol::XwidgetId::new(7),
        neomacs_display_protocol::WebViewId::new(91),
        presentation(10.0, 20.0, content, 100.0),
    );

    assert_eq!(
        webview_glyph_hit_test(&glyphs.glyphs, settled_frame_point(15.0, 25.0)),
        None
    );
    assert!(webview_glyph_hit_test(&glyphs.glyphs, settled_frame_point(25.0, 35.0)).is_some());
}

/// A slot cropped at the right edge does not shrink the pointer target:
/// the widget is still its own size behind the text-area clip, so a
/// point inside the clip but past the cropped slot still hits it.
#[test]
fn hit_testing_uses_the_widgets_own_extent_not_the_cropped_slot() {
    let mut glyphs = neomacs_display_protocol::FrameGlyphBuffer::new();
    glyphs.set_draw_context(
        neomacs_display_protocol::DisplayWindowId::new(1),
        neomacs_display_protocol::GlyphRowRole::Text,
        Some(neomacs_display_protocol::Rect::new(0.0, 0.0, 400.0, 100.0)),
    );
    let content = neomacs_display_protocol::XwidgetContentExtent::new(600.0, 40.0).expect("extent");
    glyphs.add_xwidget(
        neomacs_display_protocol::XwidgetId::new(7),
        neomacs_display_protocol::WebViewId::new(91),
        presentation(8.0, 10.0, content, 304.0),
    );

    assert_eq!(
        webview_glyph_hit_test(&glyphs.glyphs, settled_frame_point(350.0, 20.0)),
        Some(WebViewPointerHit {
            view: neomacs_display_protocol::WebViewId::new(91),
            position: WebContentPoint::new(342.0, 10.0),
        })
    );
    assert_eq!(
        webview_glyph_hit_test(&glyphs.glyphs, settled_frame_point(450.0, 20.0)),
        None,
        "past the clip nothing of the widget is visible"
    );
}

#[test]
fn validate_webview_pointer_capture_clears_stale_scene_and_isolates_windows() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct TargetToken {
        view: u32,
        scene_revision: u64,
    }

    let win_a = WindowId::from_raw(1);
    let win_b = WindowId::from_raw(2);
    let rev1 = TargetToken {
        view: 11,
        scene_revision: 1,
    };
    let rev2 = TargetToken {
        view: 11,
        scene_revision: 2,
    };
    let capture = WebViewPointerCapture {
        window_id: win_a,
        target: rev1,
        surface_origin_x: 10.0,
        surface_origin_y: 20.0,
    };

    // 1. Live matching scene revision on owning window retains capture.
    let mut slot = Some(capture);
    assert_eq!(
        RenderApp::validate_webview_pointer_capture(&mut slot, win_a, |_| Some(rev1)),
        Some(capture)
    );
    assert_eq!(slot, Some(capture));

    // 2. Events on a different native window do not use or clear win_a's capture.
    assert_eq!(
        RenderApp::validate_webview_pointer_capture(&mut slot, win_b, |_| Some(rev1)),
        None
    );
    assert_eq!(
        slot,
        Some(capture),
        "other window must not clobber win_a's live capture"
    );

    // 3. Advanced scene revision invalidates and clears the stale capture.
    assert_eq!(
        RenderApp::validate_webview_pointer_capture(&mut slot, win_a, |_| Some(rev2)),
        None
    );
    assert_eq!(
        slot, None,
        "stale capture must be cleared so subsequent wheel/move events re-hit-test"
    );

    // 4. Closed / hidden view also clears the capture.
    slot = Some(capture);
    assert_eq!(
        RenderApp::validate_webview_pointer_capture(&mut slot, win_a, |_| None),
        None
    );
    assert_eq!(slot, None);
}
