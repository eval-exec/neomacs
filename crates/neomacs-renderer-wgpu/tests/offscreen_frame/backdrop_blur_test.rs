use super::*;
use neomacs_display_protocol::{
    BackdropMaterial, BlurNoiseOpacity, BlurSaturation, NonZeroBlurRadius,
};
use neomacs_renderer_wgpu::{BackdropBlurRegion, BackdropSource, SnapshotSize};

fn make_stripe_frame() -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    frame.background_alpha = 1.0;
    // Left half pure white, right half pure black: sharp vertical step at x = W/2 (48).
    frame.glyphs.push(FrameGlyph::Stretch {
        window_id: DisplayWindowId::new(1),
        row_role: GlyphRowRole::Text,
        clip_rect: None,
        slot_id: DisplaySlotId::from_pixels(
            DisplayWindowId::new(1),
            neomacs_display_protocol::Px(0.0),
            neomacs_display_protocol::Px(0.0),
            neomacs_display_protocol::Px(48.0),
            neomacs_display_protocol::Px(H as f32),
        ),
        glyph_role: neomacs_display_protocol::frame_glyphs::GlyphRole::Content(
            neomacs_display_protocol::frame_glyphs::ContentRole::Source,
        ),
        bidi_level: 0,
        x: 0.0,
        y: 0.0,
        width: 48.0,
        height: H as f32,
        bg: Color::WHITE,
        face_id: FaceId::new(0),
        box_vertical_edges: BoxVerticalEdges::default(),
    });
    frame
}

fn make_region(rect: FrameRect, material: BackdropMaterial) -> BackdropBlurRegion {
    BackdropBlurRegion {
        rect,
        clip: None,
        corner_radius: 0.0,
        material,
        opacity: 1.0,
        glass_edge_opacity: 0.0,
    }
}

#[test]
fn dual_kawase_blur_smooths_sharp_step_and_clips_to_rounded_rect() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let frame = make_stripe_frame();
    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");

    // 1. Render sharp white|black split into both `source` (snapshot) and `h.view` (destination).
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );
    let sharp = read_back(&h);
    // Confirm the sharp step edge exists before blur: white at x=46, black at x=50.
    assert!(px(&sharp, 46, 32)[2] > 240);
    assert!(px(&sharp, 50, 32)[2] < 15);

    // 2. Apply Dual Kawase blur inside a centered rounded rectangle spanning the step edge
    //    (x in 24..72, y in 12..52, corner_radius = 12).
    let material = BackdropMaterial::new(
        NonZeroBlurRadius::try_new(10.0).expect("positive radius"),
        BlurSaturation::NEUTRAL,
        Color::TRANSPARENT,
        BlurNoiseOpacity::NONE,
    );
    let region = BackdropBlurRegion {
        rect: FrameRect::new(24.0, 12.0, 48.0, 40.0).expect("valid blur rect"),
        clip: None,
        corner_radius: 12.0,
        material,
        opacity: 1.0,
        glass_edge_opacity: 0.0,
    };
    let backdrop = BackdropSource::new(source.view(), size);
    h.renderer
        .render_backdrop_blur_regions(backdrop, &h.view, &[region]);
    let blurred = read_back(&h);

    // Pixels outside the blur rect must remain bit-identical to the sharp scene.
    assert_eq!(
        px(&blurred, 4, 4),
        px(&sharp, 4, 4),
        "outside-left pixels must stay unblurred"
    );
    assert_eq!(
        px(&blurred, 90, 4),
        px(&sharp, 90, 4),
        "outside-right pixels must stay unblurred"
    );
    // Corner pixel (25, 13) lies inside the bounding box (24..72, 12..52) but OUTSIDE
    // the 12px rounded corner SDF, so it must stay unblurred white!
    assert_eq!(
        px(&blurred, 25, 13),
        px(&sharp, 25, 13),
        "rounded-rect corner outside SDF must remain sharp"
    );

    // Inside the blurred region near the step edge (x=46 and x=50, y=32),
    // white and black must have blended smoothly into mid-gray values!
    let left_of_seam = px(&blurred, 46, 32)[2];
    let right_of_seam = px(&blurred, 50, 32)[2];
    assert!(
        left_of_seam < 235 && left_of_seam > 40,
        "white side near seam must soften via Gaussian/Kawase blur, got {left_of_seam}"
    );
    assert!(
        right_of_seam > 20 && right_of_seam < 220,
        "black side near seam must soften via Gaussian/Kawase blur, got {right_of_seam}"
    );
    assert!(
        left_of_seam >= right_of_seam,
        "blur gradient must remain monotonic across the white->black edge ({left_of_seam} vs {right_of_seam})"
    );

    // 3. Releasing targets drops pyramid textures cleanly without error.
    h.renderer.release_backdrop_blur_targets();
}

#[test]
fn dual_kawase_blur_tint_shifts_backdrop_color() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    frame.background_alpha = 1.0;

    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );

    // Blue-tinted frosted glass over pure black must shift the interior blue channel up.
    let region = make_region(
        FrameRect::new(16.0, 16.0, 64.0, 32.0).expect("valid rect"),
        BackdropMaterial::new(
            NonZeroBlurRadius::try_new(8.0).expect("positive radius"),
            BlurSaturation::NEUTRAL,
            Color::new(0.0, 0.0, 1.0, 0.5),
            BlurNoiseOpacity::NONE,
        ),
    );
    let backdrop = BackdropSource::new(source.view(), size);
    h.renderer
        .render_backdrop_blur_regions(backdrop, &h.view, &[region]);
    let tinted = read_back(&h);
    // `px()` returns RGBA bytes (swizzled from BGRA8UnormSrgb): linear 0.5 blue -> sRGB ~188.
    let center = px(&tinted, 48, 32);
    assert!(
        center[2] > 150 && center[0] < 10 && center[1] < 10,
        "blue frosted tint must illuminate blue channel over black, got RGBA {center:?}"
    );
    let outside = px(&tinted, 4, 4);
    assert_eq!(outside[2], 0, "pixels outside tint region stay black");
}

#[test]
fn larger_kawase_radius_spreads_energy_further_across_step_edge() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let frame = make_stripe_frame();
    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );

    let render_with_radius = |h: &mut Harness, radius_px: f32| {
        h.renderer.render_frame_glyphs(
            &h.view,
            &frame,
            &mut h.atlas,
            mapping_for(&frame, W, H),
            false,
            None,
            None,
            None,
            None,
            None,
        );
        let region = make_region(
            FrameRect::new(0.0, 0.0, W as f32, H as f32).expect("full-frame rect"),
            BackdropMaterial::soft_focus(
                NonZeroBlurRadius::try_new(radius_px).expect("positive radius"),
            ),
        );
        let backdrop = BackdropSource::new(source.view(), size);
        h.renderer
            .render_backdrop_blur_regions(backdrop, &h.view, &[region]);
        read_back(h)
    };

    let small = render_with_radius(&mut h, 2.0);
    let wide = render_with_radius(&mut h, 24.0);

    // 10 pixels into the black right half (x = 58), a 24px blur spreads
    // significantly more white energy than a 2px blur.
    let small_far = px(&small, 58, 32)[0];
    let wide_far = px(&wide, 58, 32)[0];
    assert!(
        wide_far > small_far + 20,
        "24px Dual Kawase blur ({wide_far}) must spread noticeably further than 2px blur ({small_far})"
    );
}

#[test]
fn dual_kawase_impulse_response_peaks_at_center_without_hollow_rings() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    frame.background_alpha = 1.0;
    // Small bright impulse centered at (48, 32).
    frame.glyphs.push(FrameGlyph::Stretch {
        window_id: DisplayWindowId::new(1),
        row_role: GlyphRowRole::Text,
        clip_rect: None,
        slot_id: DisplaySlotId::from_pixels(
            DisplayWindowId::new(1),
            neomacs_display_protocol::Px(46.0),
            neomacs_display_protocol::Px(30.0),
            neomacs_display_protocol::Px(4.0),
            neomacs_display_protocol::Px(4.0),
        ),
        glyph_role: neomacs_display_protocol::frame_glyphs::GlyphRole::Content(
            neomacs_display_protocol::frame_glyphs::ContentRole::Source,
        ),
        bidi_level: 0,
        x: 46.0,
        y: 30.0,
        width: 4.0,
        height: 4.0,
        bg: Color::WHITE,
        face_id: FaceId::new(0),
        box_vertical_edges: BoxVerticalEdges::default(),
    });

    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );

    // Radii chosen specifically where fractional Kawase offset is high (> 0.5),
    // which previously produced hollow diamond ringing when upsample used 1/src_size.
    for radius_px in [3.5_f32, 7.5, 15.0] {
        h.renderer.render_frame_glyphs(
            &h.view,
            &frame,
            &mut h.atlas,
            mapping_for(&frame, W, H),
            false,
            None,
            None,
            None,
            None,
            None,
        );
        let region = make_region(
            FrameRect::new(0.0, 0.0, W as f32, H as f32).expect("full-frame rect"),
            BackdropMaterial::soft_focus(
                NonZeroBlurRadius::try_new(radius_px).expect("positive radius"),
            ),
        );
        let backdrop = BackdropSource::new(source.view(), size);
        h.renderer
            .render_backdrop_blur_regions(backdrop, &h.view, &[region]);
        let buf = read_back(&h);
        let center = px(&buf, 48, 32)[0];
        let near = px(&buf, 54, 32)[0];
        let far = px(&buf, 64, 32)[0];
        assert!(
            center >= near && near >= far && center > 0,
            "impulse response at r={radius_px} must peak at center without hollow rings: center={center}, near={near}, far={far}"
        );
    }
}

#[test]
fn dual_kawase_blur_preserves_translucent_background_alpha() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::new(0.2, 0.4, 0.6, 1.0);
    frame.background_alpha = 0.5;

    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );
    let before = read_back(&h);
    let alpha_before = px(&before, 48, 32)[3];
    assert!(
        (115..=140).contains(&alpha_before),
        "expected ~0.5 translucent alpha before blur, got {alpha_before}"
    );

    let region = make_region(
        FrameRect::new(16.0, 16.0, 64.0, 32.0).expect("valid rect"),
        BackdropMaterial::soft_focus(NonZeroBlurRadius::try_new(8.0).expect("positive radius")),
    );
    let backdrop = BackdropSource::new(source.view(), size);
    h.renderer
        .render_backdrop_blur_regions(backdrop, &h.view, &[region]);
    let after = read_back(&h);
    let alpha_after = px(&after, 48, 32)[3];
    assert!(
        alpha_before.abs_diff(alpha_after) <= 4,
        "backdrop blur with transparent tint must preserve translucent window alpha ({alpha_before} vs {alpha_after})"
    );
}

#[test]
fn dual_kawase_blur_respects_hidpi_scale_and_gpu_clip_scissor() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let scale = 2.0_f32;
    h.renderer.set_scale_factor(scale);
    let logical_w = W as f32 / scale;
    let logical_h = H as f32 / scale;
    let mut frame = FrameGlyphBuffer::with_size(logical_w, logical_h);
    frame.background = Color::BLACK;
    frame.background_alpha = 1.0;

    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");
    let mapping = mapping_for_scale(&frame, W, H, scale);
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping,
        false,
        None,
        None,
        None,
        None,
        None,
    );
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping,
        false,
        None,
        None,
        None,
        None,
        None,
    );

    // Logical rect covers x=[8..40], y=[4..28] -> physical x=[16..80], y=[8..56],
    // clipped in logical space to x=[8..24] -> physical x=[16..48].
    let region = BackdropBlurRegion {
        rect: FrameRect::new(8.0, 4.0, 32.0, 24.0).expect("valid logical rect"),
        clip: Some(FrameRect::new(8.0, 4.0, 16.0, 24.0).expect("valid logical clip")),
        corner_radius: 0.0,
        material: BackdropMaterial::new(
            NonZeroBlurRadius::try_new(6.0).expect("positive radius"),
            BlurSaturation::NEUTRAL,
            Color::new(0.0, 1.0, 0.0, 0.5),
            BlurNoiseOpacity::NONE,
        ),
        opacity: 1.0,
        glass_edge_opacity: 0.0,
    };
    let backdrop = BackdropSource::new(source.view(), size);
    h.renderer
        .render_backdrop_blur_regions(backdrop, &h.view, &[region]);
    let out = read_back(&h);

    // Inside physical clip (x=32, y=32): green tint present.
    assert!(
        px(&out, 32, 32)[1] > 150,
        "inside HiDPI scissored blur rect must be green-tinted, got {:?}",
        px(&out, 32, 32)
    );
    // Inside logical rect but outside clip (x=60, y=32): must remain untouched black!
    assert_eq!(
        px(&out, 60, 32)[1],
        0,
        "region outside GPU clip scissor must remain untouched"
    );
}

#[test]
fn chrome_text_overlay_scissor_protects_header_line_while_redrawing_mode_line() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::BLACK;
    frame.background_alpha = 1.0;

    // Face with a bright white box border so both HeaderLine and ModeLine draw
    // deterministic chrome box borders when `want_overlay = true`.
    let face_id = FaceId::new(1);
    frame.set_face(
        face_id,
        Color::WHITE,
        Some(Color::BLACK),
        400,
        false,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    let face = frame.faces.get_mut(&face_id).unwrap();
    face.attributes |= FaceAttributes::BOX;
    face.box_type = BoxType::Line;
    face.box_color = Some(Color::WHITE);
    face.box_line_width = 2.into();

    // Header-line boxed stretch at top (y = 0..12).
    frame.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::HeaderLine, None);
    frame.add_stretch(4.0, 0.0, 88.0, 12.0, Color::BLACK, face_id, true);

    // Mode-line boxed stretch at bottom (y = 52..64).
    frame.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::ModeLine, None);
    frame.add_stretch(4.0, 52.0, 88.0, 12.0, Color::BLACK, face_id, true);

    // Start from a pure black surface (`h.view`) so any pixel painted by
    // `render_chrome_text_overlay` is immediately detectable.
    let mut blank = FrameGlyphBuffer::with_size(W as f32, H as f32);
    blank.background = Color::BLACK;
    blank.background_alpha = 1.0;
    h.renderer.render_frame_glyphs(
        &h.view,
        &blank,
        &mut h.atlas,
        mapping_for(&blank, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );

    // Scissor strictly to the mode-line band (y = 52..64).
    let ml_clip = FrameRect::new(0.0, 52.0, W as f32, 12.0).expect("mode-line rect");
    h.renderer.render_chrome_text_overlay(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        None,
        &[ml_clip],
    );
    let out = read_back(&h);

    // Header-line band (y = 0..12) must remain completely untouched black!
    let header_max = (0..12)
        .flat_map(|y| (0..W).map(move |x| (x, y)))
        .map(|(x, y)| px(&out, x, y)[0])
        .max()
        .unwrap_or(0);
    assert_eq!(
        header_max, 0,
        "header-line must not be double-drawn when scissored to mode-line"
    );

    // Mode-line band (y = 52..64) must have its white box border drawn!
    let mode_line_max = (52..64)
        .flat_map(|y| (0..W).map(move |x| (x, y)))
        .map(|(x, y)| px(&out, x, y)[0])
        .max()
        .unwrap_or(0);
    assert!(
        mode_line_max > 200,
        "mode-line overlay must draw inside its scissor band, got max={mode_line_max}"
    );
}

#[test]
fn dual_kawase_pyramid_is_counted_and_retired_in_gpu_budget() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let baseline_unpooled = h.renderer.gpu_budget().unpooled_bytes();
    let frame = make_stripe_frame();
    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );

    let region = make_region(
        FrameRect::new(0.0, 0.0, W as f32, H as f32).expect("full-frame rect"),
        BackdropMaterial::soft_focus(NonZeroBlurRadius::try_new(16.0).expect("positive radius")),
    );
    let backdrop = BackdropSource::new(source.view(), size);
    h.renderer
        .render_backdrop_blur_regions(backdrop, &h.view, &[region]);

    let after_blur_unpooled = h.renderer.gpu_budget().unpooled_bytes();
    assert!(
        after_blur_unpooled > baseline_unpooled,
        "Dual Kawase pyramid must be charged in GpuBudget unpooled_bytes ({baseline_unpooled} -> {after_blur_unpooled})"
    );

    h.renderer.release_backdrop_blur_targets();
    assert_eq!(
        h.renderer.gpu_budget().unpooled_bytes(),
        baseline_unpooled,
        "releasing backdrop blur targets must retire the pyramid from GpuBudget"
    );
}

#[test]
fn deferred_mode_line_pass_omits_mode_line_from_backdrop_and_overlay_preserves_glass() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    // Bright blue window backdrop with fully opaque `background_alpha = 1.0`.
    frame.background = Color::BLUE;
    frame.background_alpha = 1.0;

    // Mode-line face has a pure black opaque background and white foreground.
    let ml_face = FaceId::new(2);
    frame.set_face(
        ml_face,
        Color::WHITE,
        Some(Color::BLACK),
        400,
        false,
        0,
        None,
        0,
        None,
        0,
        None,
    );
    frame.set_draw_context(DisplayWindowId::new(1), GlyphRowRole::ModeLine, None);
    frame.add_stretch(0.0, 48.0, W as f32, 16.0, Color::BLACK, ml_face, true);
    frame.add_char('A', 16.0, 48.0, 12.0, 16.0, 12.0, true);

    // 1. Render with `ModeLineChromePass::DeferredToBackdropBlur`: the mode-line
    //    band (y = 48..64) must remain pure blue backdrop (NO black mode-line fill
    //    or white text baked into the blur source!).
    h.renderer.render_frame_glyphs_with_mode_line_pass(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
        neomacs_renderer_wgpu::ModeLineChromePass::DeferredToBackdropBlur,
    );
    let backdrop = read_back(&h);
    let ml_backdrop_px = px(&backdrop, 20, 56);
    assert!(
        ml_backdrop_px[2] > 240 && ml_backdrop_px[0] < 10 && ml_backdrop_px[1] < 10,
        "deferred mode-line pass must leave clean blue backdrop without mode-line fill/labels, got RGBA {ml_backdrop_px:?}"
    );

    // 2. Now draw the mode-line text overlay onto the blue backdrop even though
    //    `background_alpha == 1.0`: `TransparentOverlay` must NOT paint opaque
    //    black face-background quads over the blue glass around the glyph!
    let ml_clip = FrameRect::new(0.0, 48.0, W as f32, 16.0).expect("mode-line rect");
    h.renderer.render_chrome_text_overlay(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        None,
        &[ml_clip],
    );
    let overlay = read_back(&h);
    // Inside the glyph's bounding cell (16..28, 48..64), empty corners of the
    // character cell must still show pure blue backdrop (not black `ml_face` bg!).
    let cell_corner = px(&overlay, 16, 49);
    assert!(
        cell_corner[2] > 220,
        "overlay glyph must blend transparently onto frosted glass without painting old black face background, got RGBA {cell_corner:?}"
    );
}

#[test]
fn shared_backdrop_source_reuses_kawase_pyramid_and_avoids_steady_state_uniform_allocs() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let frame = make_stripe_frame();
    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );

    let material =
        BackdropMaterial::soft_focus(NonZeroBlurRadius::try_new(12.0).expect("positive radius"));
    let region_a = make_region(
        FrameRect::new(8.0, 8.0, 32.0, 24.0).expect("rect A"),
        material,
    );
    let region_b = make_region(
        FrameRect::new(48.0, 24.0, 32.0, 24.0).expect("rect B"),
        material,
    );

    // One frame-scoped `BackdropSource` shared across two separate calls
    // (simulating mode-line blur followed by child-frame blur at the same radius).
    let frame1 = BackdropSource::new(source.view(), size);
    h.renderer
        .render_backdrop_blur_regions(frame1, &h.view, &[region_a]);
    let after_first = h.renderer.backdrop_blur_stats();
    assert_eq!(after_first.pyramid_passes, 1);
    assert_eq!(after_first.pyramid_cache_hits, 0);
    assert_eq!(after_first.composite_draws, 1);

    h.renderer
        .render_backdrop_blur_regions(frame1, &h.view, &[region_b]);
    let after_second = h.renderer.backdrop_blur_stats();
    assert_eq!(
        after_second.pyramid_passes, 1,
        "second consumer sharing the same BackdropSource + radius must NOT re-run the Kawase pyramid"
    );
    assert_eq!(after_second.pyramid_cache_hits, 1);
    assert_eq!(after_second.composite_draws, 2);

    // Next frame mints a fresh `BackdropSource` epoch: pyramid runs once more,
    // and persistent dynamic uniform rings allocate ZERO new GPU buffers.
    let allocs_before_frame2 = after_second.uniform_buffer_allocations;
    let frame2 = BackdropSource::new(source.view(), size);
    h.renderer
        .render_backdrop_blur_regions(frame2, &h.view, &[region_a, region_b]);
    let after_frame2 = h.renderer.backdrop_blur_stats();
    assert_eq!(after_frame2.pyramid_passes, 2);
    assert_eq!(after_frame2.composite_draws, 4);
    assert_eq!(
        after_frame2.uniform_buffer_allocations, allocs_before_frame2,
        "steady-state frames must allocate zero new uniform buffers"
    );
}

#[test]
fn dual_kawase_pyramid_degrades_gracefully_when_gpu_budget_refuses_admission() {
    let Some(mut h) = try_harness() else {
        return;
    };
    let frame = make_stripe_frame();
    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );
    let sharp = read_back(&h);

    // Fill the GPU budget up to its ceiling using an unpooled glyph-atlas census
    // entry so the Dual Kawase pyramid cannot fit.
    let limit = h.renderer.gpu_budget().limit_bytes().get();
    let remaining = limit.saturating_sub(h.renderer.gpu_budget().in_use_bytes());
    h.renderer.record_glyph_atlas_bytes(
        neomacs_renderer_wgpu::GpuBudgetOwner::FrameWindow(999),
        remaining,
    );

    let region = make_region(
        FrameRect::new(0.0, 0.0, W as f32, H as f32).expect("full-frame rect"),
        BackdropMaterial::soft_focus(NonZeroBlurRadius::try_new(16.0).expect("positive radius")),
    );
    let backdrop = BackdropSource::new(source.view(), size);
    h.renderer
        .render_backdrop_blur_regions(backdrop, &h.view, &[region]);

    // Degraded cleanly: zero pyramid passes executed, budget not exceeded,
    // destination pixels untouched.
    assert_eq!(h.renderer.backdrop_blur_stats().pyramid_passes, 0);
    assert!(h.renderer.gpu_budget().in_use_bytes() <= limit);
    assert_eq!(read_back(&h), sharp);
    h.renderer.forget_gpu_budget_frame_window(999);
}

#[test]
fn deeper_batch_rebuild_never_reads_blank_cached_pyramid_for_earlier_region() {
    let Some(mut h) = try_harness() else {
        return;
    };
    // Solid pure white backdrop: any uninitialized/blank pyramid texture would
    // composite as black (0) instead of white (~255).
    let mut frame = FrameGlyphBuffer::with_size(W as f32, H as f32);
    frame.background = Color::WHITE;
    frame.background_alpha = 1.0;

    let size = SnapshotSize::new(W, H).expect("non-zero test extent");
    let source = h
        .renderer
        .acquire_snapshot(size)
        .expect("acquire offscreen backdrop snapshot");
    h.renderer.render_frame_glyphs(
        source.view(),
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );
    h.renderer.render_frame_glyphs(
        &h.view,
        &frame,
        &mut h.atlas,
        mapping_for(&frame, W, H),
        false,
        None,
        None,
        None,
        None,
        None,
    );

    let r_small = BackdropMaterial::soft_focus(
        NonZeroBlurRadius::try_new(4.0).expect("positive small radius"),
    );
    let r_deep = BackdropMaterial::soft_focus(
        NonZeroBlurRadius::try_new(24.0).expect("positive deep radius"),
    );
    let left = make_region(
        FrameRect::new(4.0, 4.0, 36.0, 48.0).expect("left rect"),
        r_small,
    );
    let right = make_region(
        FrameRect::new(52.0, 4.0, 36.0, 48.0).expect("right rect"),
        r_deep,
    );

    // 1. Seed a shallow 2-level pyramid cached at `r=4.0` for `backdrop`.
    let backdrop = BackdropSource::new(source.view(), size);
    h.renderer
        .render_backdrop_blur_regions(backdrop, &h.view, &[left]);

    // 2. Now submit `[left (r=4.0), right (r=24.0)]` on the SAME `backdrop`:
    //    `r=24.0` requires rebuilding a deeper 4-level pyramid, which MUST
    //    invalidate the cached `r=4.0` entry so `left` re-runs instead of
    //    sampling blank reallocated textures.
    h.renderer
        .render_backdrop_blur_regions(backdrop, &h.view, &[left, right]);
    let out = read_back(&h);
    let left_px = px(&out, 22, 28);
    let right_px = px(&out, 70, 28);
    assert!(
        left_px[0] > 240 && left_px[1] > 240 && left_px[2] > 240,
        "earlier r=4.0 region must stay white after deeper pyramid rebuild, got RGBA {left_px:?}"
    );
    assert!(
        right_px[0] > 240 && right_px[1] > 240 && right_px[2] > 240,
        "later r=24.0 region must also stay white, got RGBA {right_px:?}"
    );
}
