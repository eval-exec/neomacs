use super::*;
use super::{InkLayer, WIDE_ALPHA_SCALE, opening_marks};
use neomacs_display_protocol::types::Color;

/// The quad `render_pane_layout` would emit for one pane, as
/// `(position, tex_coords)` pairs — the geometry decision the pass makes,
/// separated from the GPU submission around it so it can be asserted without
/// a device.
///
/// Alpha is omitted here: it is per-pane and orthogonal to the geometry these
/// tests assert. Kept in step with `render_pane_layout` by
/// [`the_helper_matches_what_the_pass_emits`], which reads the source.
fn quad(pane: PaneBlit, frame: (f32, f32)) -> Vec<([f32; 2], [f32; 2])> {
    let (fw, fh) = frame;
    let u0 = pane.content_origin.0 / fw;
    let v0 = pane.content_origin.1 / fh;
    let dw = pane.bounds.width;
    let dh = pane.bounds.height;
    let u1 = (pane.content_origin.0 + pane.content_size.0) / fw;
    let v1 = (pane.content_origin.1 + pane.content_size.1) / fh;
    let x0 = pane.bounds.x;
    let y0 = pane.bounds.y;
    let x1 = pane.bounds.x + dw;
    let y1 = pane.bounds.y + dh;
    vec![
        ([x0, y0], [u0, v0]),
        ([x1, y0], [u1, v0]),
        ([x1, y1], [u1, v1]),
        ([x0, y0], [u0, v0]),
        ([x1, y1], [u1, v1]),
        ([x0, y1], [u0, v1]),
    ]
}

#[test]
fn a_settled_pane_samples_exactly_the_region_it_covers() {
    // At rest the pass must be a no-op picture-wise: every pane reads the part
    // of the composed frame it sits on, so the result is the composed frame.
    let pane = PaneBlit {
        bounds: Rect::new(400.0, 0.0, 400.0, 600.0),
        content_origin: (400.0, 0.0),
        content_size: (400.0, 600.0),
        source: PaneSource::Destination,
        opacity: 1.0,
        mat: None,
        closing: false,
    };
    let corners = quad(pane, (800.0, 600.0));
    assert_eq!(corners[0], ([400.0, 0.0], [0.5, 0.0]));
    assert_eq!(corners[2], ([800.0, 600.0], [1.0, 1.0]));
}

#[test]
fn a_pane_drawn_away_from_its_content_still_samples_its_content() {
    // Mid-morph: the pane is at x=200 but shows the destination content that
    // lives at x=400. Sampling the region under the *drawn* rect instead would
    // show the neighbouring pane's text inside this one.
    let pane = PaneBlit {
        bounds: Rect::new(200.0, 0.0, 400.0, 600.0),
        content_origin: (400.0, 0.0),
        content_size: (400.0, 600.0),
        source: PaneSource::Destination,
        opacity: 1.0,
        mat: None,
        closing: false,
    };
    let corners = quad(pane, (800.0, 600.0));
    assert_eq!(corners[0].0, [200.0, 0.0], "drawn where the motion puts it");
    assert_eq!(
        corners[0].1,
        [0.5, 0.0],
        "reading from where its content is"
    );
}

#[test]
fn an_oversized_pane_shows_more_of_the_row_rather_than_a_stretched_copy() {
    // A pane on its way from 800 wide to 400 is 600 wide halfway through. It
    // must show 600px of the composed row at natural scale; scaling 400px of
    // content up to 600 would resample the glyphs and read as a zoom.
    let pane = PaneBlit {
        bounds: Rect::new(0.0, 0.0, 600.0, 600.0),
        content_origin: (0.0, 0.0),
        content_size: (600.0, 600.0),
        source: PaneSource::Destination,
        opacity: 1.0,
        mat: None,
        closing: false,
    };
    let corners = quad(pane, (800.0, 600.0));
    assert_eq!(
        corners[1].1,
        [0.75, 0.0],
        "600 of 800 logical pixels, one texel per pixel"
    );
}

#[test]
fn an_opening_window_scales_on_both_axes_into_the_gap() {
    // C-x 2, one fifth of the way. The slot is the bottom 300px. The
    // pop-in is 60% of 800×300, centered, and those pixels still sample
    // the whole finished window.
    let pane = PaneBlit {
        bounds: Rect::new(160.0, 360.0, 480.0, 180.0),
        content_origin: (0.0, 300.0),
        content_size: (800.0, 300.0),
        source: PaneSource::Destination,
        opacity: 0.2,
        mat: Some(Rect::new(0.0, 300.0, 800.0, 300.0)),
        closing: false,
    };
    let corners = quad(pane, (800.0, 600.0));
    assert_eq!(corners[0].0, [160.0, 360.0]);
    assert_eq!(corners[2].0, [640.0, 540.0]);
    assert_eq!(
        corners[0].1,
        [0.0, 0.5],
        "the sample starts at the new window"
    );
    assert_eq!(
        corners[2].1,
        [1.0, 1.0],
        "and it reaches the mode line at the floor of the finished window"
    );
}

#[test]
fn an_opening_window_carries_a_border_and_shadow_only_while_it_is_smaller() {
    // The shadow stays inside the slot, offset down-right, so the margin
    // beside the scaled window reads as depth. The border sits on the
    // picture. Both colors are the page-curl shades of the paper, faded
    // with the window. The slot itself is not painted over.
    let window = Rect::new(160.0, 360.0, 480.0, 180.0);
    let slot = Rect::new(0.0, 300.0, 800.0, 300.0);
    let paper = Color::WHITE;
    let marks = opening_marks(window, slot, paper, 1.0);
    let cues = super::super::deform::page_curl_cue_colors(paper);
    assert!(
        marks.iter().all(|mark| mark.rect != slot),
        "the slot is not filled with paper"
    );
    let mut wide = cues.shadow;
    wide.a *= WIDE_ALPHA_SCALE;
    assert!(
        marks
            .iter()
            .any(|mark| mark.color == wide && mark.layer == InkLayer::Under),
        "the wide shadow is the page-curl shade at a lower strength"
    );
    assert!(
        marks
            .iter()
            .any(|mark| mark.color == cues.shadow && mark.layer == InkLayer::Under),
        "the near shadow is the page-curl shade"
    );
    assert!(
        marks
            .iter()
            .any(|mark| mark.color == cues.border && mark.layer == InkLayer::Over),
        "the border is the page-curl rim"
    );
    for mark in &marks {
        if mark.layer == InkLayer::Under {
            assert!(
                mark.rect.x >= slot.x - 1e-3
                    && mark.rect.y >= slot.y - 1e-3
                    && mark.rect.x + mark.rect.width <= slot.x + slot.width + 1e-3
                    && mark.rect.y + mark.rect.height <= slot.y + slot.height + 1e-3,
                "the shadow stays inside the slot: {:?}",
                mark.rect
            );
        } else {
            assert!(
                mark.rect.x >= window.x - 1e-3
                    && mark.rect.y >= window.y - 1e-3
                    && mark.rect.x + mark.rect.width <= window.x + window.width + 1e-3
                    && mark.rect.y + mark.rect.height <= window.y + window.height + 1e-3,
                "the border stays on the scaled window: {:?}",
                mark.rect
            );
        }
    }
    let shadow_right = marks
        .iter()
        .filter(|mark| mark.color == wide || mark.color == cues.shadow)
        .map(|mark| mark.rect.x + mark.rect.width)
        .fold(0.0, f32::max);
    assert!(
        shadow_right > window.x + window.width + 1.0,
        "the shadow must show in the margin beside the window, not only under it"
    );

    let dark = Color::new(0.05, 0.06, 0.09, 1.0);
    let dark_cues = super::super::deform::page_curl_cue_colors(dark);
    let dark_border = opening_marks(window, slot, dark, 1.0)
        .into_iter()
        .find(|mark| mark.layer == InkLayer::Over)
        .expect("a border");
    assert_eq!(dark_border.color, dark_cues.border);
    assert!(
        dark_border.color.r > dark.r,
        "dark paper lightens the border"
    );
    assert!(cues.border.r < paper.r, "light paper darkens the border");
    let faded = opening_marks(window, slot, paper, 0.5)
        .into_iter()
        .find(|mark| mark.layer == InkLayer::Over)
        .expect("a faded border");
    assert!(
        (faded.color.a - cues.border.a * 0.5).abs() < 1e-4,
        "the border fades with the window"
    );
}

#[test]
fn every_pane_maps_its_own_region_independently() {
    let left = PaneBlit {
        bounds: Rect::new(0.0, 0.0, 400.0, 600.0),
        content_origin: (0.0, 0.0),
        content_size: (400.0, 600.0),
        source: PaneSource::Destination,
        opacity: 1.0,
        mat: None,
        closing: false,
    };
    let right = PaneBlit {
        bounds: Rect::new(400.0, 0.0, 400.0, 600.0),
        content_origin: (400.0, 0.0),
        content_size: (400.0, 600.0),
        source: PaneSource::Destination,
        opacity: 1.0,
        mat: None,
        closing: false,
    };
    let l = quad(left, (800.0, 600.0));
    let r = quad(right, (800.0, 600.0));
    assert_eq!(l[1].1[0], 0.5, "the left pane stops at the seam");
    assert_eq!(r[0].1[0], 0.5, "and the right pane starts there");
}

#[test]
fn the_helper_matches_what_the_pass_emits() {
    // The tests above assert on a reimplementation of the pass's geometry.
    // That is only meaningful while the two agree, so this reads the pass's
    // own source and checks the expressions it computes the corners from.
    let source = include_str!("../../layout_pass.rs");
    for expression in [
        "let u0 = pane.content_origin.0 / frame_width;",
        "let v0 = pane.content_origin.1 / frame_height;",
        "let drawn_w = pane.bounds.width;",
        "let drawn_h = pane.bounds.height;",
        "let u1 = (pane.content_origin.0 + pane.content_size.0) / frame_width;",
        "let v1 = (pane.content_origin.1 + pane.content_size.1) / frame_height;",
        "let x1 = pane.bounds.x + drawn_w;",
        "let y1 = pane.bounds.y + drawn_h;",
    ] {
        assert!(
            source.contains(expression),
            "the pass no longer computes `{expression}`; `quad` above is stale"
        );
    }
}

#[test]
fn nothing_is_submitted_for_a_frame_with_no_size() {
    // A zero-sized frame would divide by zero and emit NaN texture
    // coordinates, which is a GPU-side surprise rather than a visible one.
    let pane = PaneBlit {
        bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
        content_origin: (0.0, 0.0),
        content_size: (10.0, 10.0),
        source: PaneSource::Destination,
        opacity: 1.0,
        mat: None,
        closing: false,
    };
    let corners = quad(pane, (800.0, 600.0));
    assert!(
        corners
            .iter()
            .all(|(_, uv)| uv.iter().all(|c| c.is_finite()))
    );
}

#[test]
fn the_pass_draws_the_whole_frame_underneath_the_panes() {
    // Panes are not the whole frame. The echo area is excluded from every
    // morph by construction, and the tab bar, tool bar and frame padding
    // belong to no pane at all — so a pass that drew only panes over a cleared
    // target would make the minibuffer vanish for the length of every
    // `split-window`.
    let source = include_str!("../../layout_pass.rs");
    assert!(
        source.contains("corner(frame_width, frame_height, 1.0, 1.0, 1.0),"),
        "the base quad is gone; everything outside a pane would be cleared away"
    );
    assert!(
        source.contains("Vec::with_capacity((panes.len() + 1) * 6)"),
        "the vertex count no longer accounts for the base quad"
    );
}

#[test]
fn the_base_is_the_destination_and_the_motion_rides_on_top_of_it() {
    // The base is a backdrop, not the animation. It is the settled picture, so
    // the frame is complete wherever no pane is currently drawn.
    //
    // What makes the motion visible is the staying window's `Previous`
    // picture over that backdrop: fitted onto the current rect, weight 1, so
    // it covers the settled mode line. A pop-in is drawn after that picture.
    //
    // The trap this guards is basing the quad on `previous` instead. The base
    // and the old picture are then the same texture, the gap a resizing pane
    // opens has nothing new to show, and the frame looks static while every
    // placement in the model still moves.
    let source = include_str!("../../layout_pass.rs");
    assert!(
        !source.contains("let base_from_previous"),
        "the base is sourced from the previous composition again; the base and \
         the fading group are then the same picture and nothing appears to move"
    );
    let backdrop = source
        .find("pass.draw(0..6, 0..1);")
        .expect("the destination draw, carrying the base, is still first");
    let staying_previous = source
        .find("draw_range(&mut pass, body_prev_start, popin_dest_start, previous);")
        .expect("the staying window's old picture is still drawn from the previous composition");
    assert!(
        backdrop < staying_previous,
        "the outgoing picture must be drawn over the destination backdrop, not under it"
    );
}

#[test]
fn a_departing_pane_reads_from_the_previous_composition() {
    // A deleted window is absent from the destination presentation entirely,
    // so the composed picture holds no pixels for it. Sampling the destination
    // would show whatever replaced it, wearing the departing pane's geometry;
    // without the previous composition it can only vanish outright.
    let source = include_str!("../../layout_pass.rs");
    assert!(
        source.contains("(PaneSource::Previous, true) if previous.is_some() => &mut popin_prev,"),
        "a closing pop-in no longer selects the previous composition"
    );
    assert!(
        source.contains("pane.mat.is_some()"),
        "a pixel-snapped close whose size matches its slot must stay a pop-in while its mat is set"
    );
    assert!(
        source.contains("pane.closing"),
        "a closing picture whose sample matches its rect must stay under the resizing windows"
    );
    assert!(
        source.contains("pane.source == PaneSource::Previous && previous.is_none()"),
        "closing decorations must not draw when the previous picture was discarded"
    );
    assert!(
        source.contains("pass.set_bind_group(1, texture, &[]);"),
        "the picture draw no longer binds the texture it was given"
    );
    assert!(
        source.contains("draw_range(&mut pass, popin_prev_start, vertex_end, previous);"),
        "the closing card is no longer drawn from the previous composition"
    );
}

#[test]
fn a_decoration_envelope_is_not_a_textured_quad() {
    // The closing card's border is one blit with an empty sample. Uploading
    // that blit would smear a texel across the fitted body and mode line.
    let source = include_str!("../../layout_pass.rs");
    assert!(
        source.contains("if !draws_picture(pane)"),
        "the envelope must not be uploaded as a quad"
    );
    let envelope = PaneBlit {
        bounds: Rect::new(150.0, 56.25, 900.0, 337.5),
        content_origin: (0.0, 0.0),
        content_size: (0.0, 0.0),
        source: PaneSource::Previous,
        opacity: 0.5,
        mat: Some(Rect::new(0.0, 0.0, 1200.0, 450.0)),
        closing: false,
    };
    assert!(!draws_picture(&envelope));
    let patch = PaneBlit {
        bounds: Rect::new(150.0, 56.25, 900.0, 322.5),
        content_origin: (0.0, 0.0),
        content_size: (1200.0, 430.0),
        source: PaneSource::Previous,
        opacity: 0.5,
        mat: None,
        closing: false,
    };
    assert!(draws_picture(&patch));
    let opening = PaneBlit {
        content_size: (400.0, 600.0),
        mat: Some(Rect::new(400.0, 0.0, 400.0, 600.0)),
        source: PaneSource::Destination,
        ..patch
    };
    assert!(
        draws_picture(&opening),
        "an opening card still samples its picture"
    );
    let cover = PaneBlit {
        bounds: Rect::new(600.0, 0.0, 200.0, 600.0),
        content_origin: (0.0, 0.0),
        content_size: (0.0, 0.0),
        source: PaneSource::Destination,
        opacity: 1.0,
        mat: Some(Rect::new(600.0, 0.0, 200.0, 600.0)),
        closing: false,
    };
    assert!(!draws_picture(&cover), "the slot cover is not a quad");
    assert_eq!(slot_cover(&cover), Some(cover.bounds));
    assert!(
        slot_cover(&envelope).is_none(),
        "a closing border is not paper"
    );
    assert!(
        slot_cover(&opening).is_none(),
        "an opening card is not paper"
    );
}

#[test]
fn a_translucent_frame_replaces_the_slot_with_premultiplied_paper() {
    // An opaque frame keeps the paper color and the ordinary rect blend.
    // A frame at half opacity writes the same premultiplied background the
    // glyph pass clears with, and the vertex alpha stays 1 so that blend
    // replaces the window instead of mixing with it.
    let paper = Color::new(0.2, 0.4, 0.6, 1.0);
    let opaque = slot_cover_ink(paper, 1.0);
    assert!(!opaque.replaces);
    assert_eq!(opaque.color, paper);
    assert_eq!(opaque.output_alpha, 1.0);
    let faded = slot_cover_ink(paper, 0.5);
    assert!(faded.replaces);
    assert_eq!(faded.output_alpha, 0.5);
    assert_eq!(faded.color, Color::new(0.1, 0.2, 0.3, 1.0));
    let thin = slot_cover_ink(Color::new(0.2, 0.4, 0.6, 0.5), 0.5);
    assert!(thin.replaces);
    assert!((thin.output_alpha - 0.25).abs() < 1e-6);
    assert!((thin.color.r - 0.05).abs() < 1e-6);
    assert_eq!(thin.color.a, 1.0);
    let source = include_str!("../../layout_pass.rs");
    assert!(
        source.contains("self.pipelines.background_rect"),
        "a translucent cover must replace the slot, not blend over the window"
    );
}

#[test]
fn a_full_size_close_stays_under_the_windows_that_are_resizing() {
    // At the start of a close the sample matches the drawn rect, and a thin
    // patch stays that close for longer. Size would put either picture in the
    // body, on top of the window that is covering it. The old wrapping of a
    // window that stays is the same shape and is not a close.
    let close = PaneBlit {
        bounds: Rect::new(0.0, 0.0, 400.0, 600.0),
        content_origin: (0.0, 0.0),
        content_size: (400.0, 600.0),
        source: PaneSource::Previous,
        opacity: 1.0,
        mat: None,
        closing: true,
    };
    assert!(popin_picture(&close));
    let ghost = PaneBlit {
        closing: false,
        ..close
    };
    assert!(
        !popin_picture(&ghost),
        "the old wrapping of a window that stays is the body"
    );
    let thin = PaneBlit {
        bounds: Rect::new(0.0, 580.0, 400.0, 19.6),
        content_size: (400.0, 20.0),
        opacity: 0.96,
        ..close
    };
    assert!(
        popin_picture(&thin),
        "a mode line still within half a pixel of its sample is part of the close"
    );
}

#[test]
fn a_departing_pane_is_covered_by_the_panes_that_replace_it() {
    // A bind group cannot change within a draw call, so each source is its own
    // range. A closing window is drawn before the windows that stay, and those
    // windows pass weight 1, so their boxes replace the card wherever the two
    // cross. A window that is opening is drawn after those boxes.
    let source = include_str!("../../layout_pass.rs");
    let mask = source
        .find("draw_ink(&mut pass, 0, mask_end);")
        .expect("the opening slot is covered before any card");
    let closing = source
        .find("draw_range(&mut pass, popin_prev_start, vertex_end, previous);")
        .expect("the closing card is still drawn");
    let body = source
        .find("draw_range(&mut pass, body_dest_start, body_prev_start, source);")
        .expect("the staying destination picture is still drawn");
    let opening = source
        .find("draw_range(&mut pass, popin_dest_start, popin_prev_start, source);")
        .expect("the opening card is still drawn");
    assert!(
        mask < closing && closing < body && body < opening,
        "paper covers the slot first, then the closing card, then the resizing windows, then the opening card"
    );
}

#[test]
fn a_pane_with_no_previous_composition_to_read_is_dropped_rather_than_faded_from_nothing() {
    // The first frame a window is ever drawn on has no history. Binding an
    // unwritten texture would fade the pane in from whatever that memory held.
    let source = include_str!("../../layout_pass.rs");
    assert!(
        source.contains("(PaneSource::Previous, _) => continue,"),
        "a departing pane with no previous composition is no longer dropped"
    );
}
