use super::*;

/// The motion sample halfway through a 100ms linear motion.
fn half_way(origin: EventTime) -> MotionSample {
    let motion = Motion::start(
        MotionSpec::Tween(TweenSpec {
            duration: MotionDuration::new(Duration::from_millis(100)).expect("positive"),
            easing: TransitionEasing::Linear,
            bezier: None,
        }),
        origin,
    )
    .expect("a tween is not instant");
    motion.sample(frame_at(origin, 50))
}

/// A 1x device grid: logical pixels are device pixels, so snapping is to whole
/// numbers and the fixtures below read as written.
fn grid() -> PixelGrid {
    PixelGrid::new(1.0)
}
use crate::render_thread::render_quality::LayoutMotionSpec;
use neomacs_display_protocol::motion_spec::MotionSpec;
use neomacs_display_protocol::motion_spec::{MotionDuration, TweenSpec};
use neomacs_display_protocol::presentation_origin::BufferModiff;
use neomacs_display_protocol::scroll_animation::TransitionEasing;
use neomacs_display_protocol::types::DisplayWindowId;
use std::time::Duration;

fn origin() -> EventTime {
    neomacs_display_protocol::frame_time::observe_platform_now()
}

fn frame_at(origin: EventTime, millis: u64) -> FrameSample {
    FrameSample::new(origin.plus(Duration::from_millis(millis)), Duration::ZERO)
}

/// A 100ms linear curve, so a sample's progress is the elapsed fraction and
/// every placement below can be read off directly.
fn linear_100ms() -> LayoutMotionSpec {
    LayoutMotionSpec::new(MotionSpec::Tween(TweenSpec {
        duration: MotionDuration::new(Duration::from_millis(100)).expect("a positive duration"),
        easing: TransitionEasing::Linear,
        bezier: None,
    }))
}

fn window(id: i64, bounds: Rect) -> WindowInfo {
    WindowInfo {
        window_id: DisplayWindowId::new(id),
        buffer_id: id as u64 + 100,
        window_start: 1,
        window_end: 100,
        buffer_size: 1000,
        buffer_modiff: BufferModiff::new(1),
        bounds,
        geometry: neomacs_display_protocol::PresentedWindowGeometry::default(),
        line_number_field: None,
        mode_line_height: 20.0,
        header_line_height: 0.0,
        tab_line_height: 0.0,
        selected: false,
        is_minibuffer: false,
        char_height: 16.0,
        buffer_name: String::from("scratch"),
        buffer_file_name: String::new(),
        modified: false,
    }
}

fn live(id: i64) -> LiveDisplayWindowId {
    LiveDisplayWindowId::try_from(DisplayWindowId::new(id)).expect("a live window id")
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w, h)
}

/// The placement of a window that is leaving, which reads the previous picture.
fn departing(sample: &LayoutSample, id: i64) -> PanePlacement {
    *sample
        .panes
        .iter()
        .find(|placement| {
            placement.window == live(id)
                && placement.source == neomacs_renderer_wgpu::PaneSource::Previous
        })
        .expect("the window was placed as departing")
}

/// The destination-sourced placement of `window` in `sample`.
///
/// A resizing pane also contributes the old picture, fitted onto its current
/// rect. That one is what is drawn; this helper is the underlayer a click
/// resolves against, so `all_placed` is what sees the visible picture.
fn placed(sample: &LayoutSample, id: i64) -> PanePlacement {
    *sample
        .panes
        .iter()
        .find(|placement| {
            placement.window == live(id)
                && placement.source == neomacs_renderer_wgpu::PaneSource::Destination
                && placement.sample_size != Some((0.0, 0.0))
        })
        .expect("the window was placed")
}

/// Paper rects covering an opening slot. They sample nothing.
fn slot_covers(sample: &LayoutSample) -> Vec<PanePlacement> {
    sample
        .panes
        .iter()
        .copied()
        .filter(|placement| {
            placement.sample_size == Some((0.0, 0.0))
                && placement.source == neomacs_renderer_wgpu::PaneSource::Destination
        })
        .collect()
}

// =======================================================================
// What counts as a morph
// =======================================================================

#[test]
fn a_window_that_kept_its_rect_is_left_out_of_the_morph() {
    // Three windows. The divider between the second and the third moves.
    // The first window's origin and size are the same, so it stays in the
    // settled picture: no scale, no fade, no border.
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
        window(3, rect(800.0, 0.0, 400.0, 600.0)),
    ];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 500.0, 600.0)),
        window(3, rect(900.0, 0.0, 300.0, 600.0)),
    ];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    assert!(
        morph.changes().all(|change| change.window() != live(1)),
        "a window whose box did not move is not a pane of the morph"
    );
    let sample = morph.sample(frame_at(origin, 50), grid());
    assert!(
        sample.panes.iter().all(|pane| pane.window != live(1)),
        "the still window is not drawn as a pop-in, a fade, or a sliding picture"
    );
    assert!(sample.panes.iter().any(|pane| pane.window == live(2)));
    assert!(sample.panes.iter().any(|pane| pane.window == live(3)));
}

#[test]
fn a_retarget_does_not_pop_in_a_window_that_kept_its_rect() {
    // A later layout, while the neighbours are still travelling, used to
    // see the still window as absent from the morph and start a pop-in on
    // it. Its box has not moved, so it stays out.
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
        window(3, rect(800.0, 0.0, 400.0, 600.0)),
    ];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 500.0, 600.0)),
        window(3, rect(900.0, 0.0, 300.0, 600.0)),
    ];
    let origin = origin();
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let further = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 600.0, 600.0)),
        window(3, rect(1000.0, 0.0, 200.0, 600.0)),
    ];
    morph.retarget(
        &further,
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the neighbours still have ground to cover");
    assert!(
        spliced.changes().all(|change| change.window() != live(1)),
        "the splice must not record the still window as entering"
    );
    let sample = spliced.sample(frame_at(origin, 50), grid());
    assert!(
        sample.panes.iter().all(|pane| pane.window != live(1)),
        "the splice frame must not draw a card for the window that stayed put"
    );
}

#[test]
fn an_unchanged_layout_is_not_a_morph() {
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    assert!(PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin()).is_none());
}

#[test]
fn a_sub_pixel_difference_is_not_a_move() {
    // Layout arrives as f32 from integer cell arithmetic; animating a rounding
    // difference would start a motion on a frame that is not moving.
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.2, 0.0, 800.0, 599.8))];
    assert!(PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin()).is_none());
}

#[test]
fn an_instant_policy_produces_no_morph_to_allocate() {
    // A reduced-motion setting must be free, not merely fast.
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 400.0, 600.0))];
    assert!(
        PaneLayoutMorph::try_new(&before, &after, LayoutMotionSpec::INSTANT, origin()).is_none()
    );
}

#[test]
fn the_minibuffer_never_participates() {
    // The echo area resizes on nearly every command; sliding it would put a
    // moving pane under the cursor while the user types.
    let mut before_mini = window(9, rect(0.0, 580.0, 800.0, 20.0));
    before_mini.is_minibuffer = true;
    let mut after_mini = window(9, rect(0.0, 540.0, 800.0, 60.0));
    after_mini.is_minibuffer = true;
    assert!(
        PaneLayoutMorph::try_new(&[before_mini], &[after_mini], linear_100ms(), origin()).is_none()
    );
}

#[test]
fn a_split_is_one_persisted_pane_and_one_entered_pane() {
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin()).expect("a morph");
    let changes: Vec<_> = morph.changes().collect();
    assert_eq!(changes.len(), 2);
    assert!(matches!(changes[0], PaneChange::Persisted { .. }));
    assert!(matches!(changes[1], PaneChange::Entered { .. }));
}

#[test]
fn deleting_a_window_leaves_one_persisted_pane_and_one_exited_pane() {
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let after = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin()).expect("a morph");
    let changes: Vec<_> = morph.changes().collect();
    assert_eq!(changes.len(), 2);
    assert!(matches!(changes[0], PaneChange::Persisted { .. }));
    assert!(matches!(
        changes[1],
        PaneChange::Exited { window, .. } if window == live(2)
    ));
}

#[test]
fn changes_are_ordered_by_window_so_a_morph_is_reproducible() {
    // The diff walks hash maps. A projection whose pane order varied between
    // two runs of the same layout change would resolve an overlapping hit
    // differently each time.
    let before = [window(7, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(7, rect(0.0, 0.0, 400.0, 600.0)),
        window(3, rect(400.0, 0.0, 200.0, 600.0)),
        window(5, rect(600.0, 0.0, 200.0, 600.0)),
    ];
    let morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin()).expect("a morph");
    let ids: Vec<_> = morph
        .changes()
        .map(|change| change.window().get())
        .collect();
    assert_eq!(ids, vec![3, 5, 7]);
}

#[test]
fn a_window_without_a_live_identity_is_skipped_rather_than_matched() {
    // A placeholder id is not an identity, so pairing two of them would pair
    // whatever happened to be published in the same slot.
    let mut placeholder = window(1, rect(0.0, 0.0, 800.0, 600.0));
    placeholder.window_id = DisplayWindowId::new(0);
    let mut moved = window(1, rect(0.0, 0.0, 400.0, 600.0));
    moved.window_id = DisplayWindowId::new(0);
    assert!(PaneLayoutMorph::try_new(&[placeholder], &[moved], linear_100ms(), origin()).is_none());
}

// =======================================================================
// Sampling
// =======================================================================

#[test]
fn every_pane_is_placed_from_one_shared_sample() {
    // Two sides of a split must agree about where their shared edge is at
    // every instant. A gap or overlap on a moving seam is far more visible
    // than the motion itself.
    let before = [
        window(1, rect(0.0, 0.0, 800.0, 600.0)),
        window(2, rect(800.0, 0.0, 0.0, 600.0)),
    ];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    for ms in [0, 25, 50, 75, 100] {
        let sample = morph.sample(frame_at(origin, ms), grid());
        let left = placed(&sample, 1);
        let right = placed(&sample, 2);
        assert!(
            (left.bounds.x + left.bounds.width - right.bounds.x).abs() < 1e-3,
            "the shared edge separated at {ms}ms"
        );
    }
}

#[test]
fn a_persisted_pane_starts_at_its_old_rect_and_arrives_at_its_new_one() {
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 400.0, 600.0))];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    assert!(
        (placed(&morph.sample(frame_at(origin, 0), grid()), 1)
            .bounds
            .width
            - 800.0)
            .abs()
            < 1e-3
    );
    assert!(
        (placed(&morph.sample(frame_at(origin, 50), grid()), 1)
            .bounds
            .width
            - 600.0)
            .abs()
            < 1e-3
    );

    let arrived = morph.sample(frame_at(origin, 100), grid());
    assert!((placed(&arrived, 1).bounds.width - 400.0).abs() < 1e-3);
    assert!(arrived.motion.finished);
}

#[test]
fn a_moving_pane_keeps_showing_its_destination_content() {
    // Interpolating the content origin as well would scroll the text inside
    // the pane while the pane travelled, which is not what a split does.
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(400.0, 0.0, 400.0, 600.0))];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    for ms in [0, 50, 100] {
        assert_eq!(
            placed(&morph.sample(frame_at(origin, ms), grid()), 1).content_origin,
            (400.0, 0.0),
            "the destination's content origin, at every instant"
        );
    }
}

#[test]
fn three_panes_stay_flush_across_both_seams_for_the_whole_motion() {
    // The claim that one shared motion coordinates N panes has only ever been
    // exercised with two. With three there are two interior seams, and a pane
    // in the middle that shrinks *and* moves — the shape that separates a
    // shared clock from per-window clocks that merely start together.
    //
    // niri, Hyprland, Neovide and swayfx all give each window its own clock and
    // rely on a non-zero gap to absorb the disagreement. Emacs panes abut, so
    // this has to hold exactly rather than nearly.
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
        window(3, rect(800.0, 0.0, 400.0, 600.0)),
    ];
    // Every pane changes: 1 grows, 2 shrinks and moves, 3 shrinks and moves.
    let after = [
        window(1, rect(0.0, 0.0, 600.0, 600.0)),
        window(2, rect(600.0, 0.0, 300.0, 600.0)),
        window(3, rect(900.0, 0.0, 300.0, 600.0)),
    ];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    for scale in [1.0, 2.0] {
        let grid = PixelGrid::new(scale);
        for ms in [0, 17, 50, 83, 100] {
            let sample = morph.sample(frame_at(origin, ms), grid);
            // `bounds` is where a pane *is*, and it is the tiling that must
            // hold: adjacent panes' bounds meet with no gap and no overlap.
            let mut edges: Vec<(f32, f32)> = (1..=3)
                .map(|id| {
                    let pane = placed(&sample, id);
                    (pane.bounds.x, pane.bounds.x + pane.bounds.width)
                })
                .collect();
            edges.sort_by(|a, b| a.0.total_cmp(&b.0));
            for pair in edges.windows(2) {
                assert_eq!(
                    pair[0].1, pair[1].0,
                    "seam opened at {ms}ms, scale {scale}: {:?} then {:?}",
                    pair[0], pair[1]
                );
            }
            // And the row is still fully covered end to end.
            assert_eq!(edges[0].0, 0.0, "left edge drifted at {ms}ms");
            assert_eq!(edges[2].1, 1200.0, "right edge drifted at {ms}ms");
        }
    }
}

#[test]
fn a_shrinking_panes_mode_line_travels_to_its_new_edge_instead_of_being_clipped() {
    // The nine-patch. A window is not a uniform picture: its mode line is
    // anchored to the bottom edge, so when the pane shrinks the old mode line
    // has somewhere to go. Blitted whole, the old picture can only be clipped —
    // the old mode line stays at the bottom of the frame and is cut away, while
    // the destination's mode line dissolves in at the new edge from frame one.
    //
    // Cut into bands, the old mode line rides the interpolated bottom edge and
    // lands exactly on its replacement.
    //
    // 1200x600 window with a 20px mode line, halving in height. At the midpoint
    // the pane covers 450, so the old mode line should be at 430 — not at 580
    // where it started, and not at 280 where it ends.
    let origin = origin();
    let insets = ChromeInsets::for_test(0.0, 20.0, 0.0, 0.0);
    let change = PaneChange::Persisted {
        window: live(1),
        from: rect(0.0, 0.0, 1200.0, 600.0),
        source: Some(rect(0.0, 0.0, 1200.0, 600.0)),
        to: rect(0.0, 0.0, 1200.0, 300.0),
        insets,
    };
    let mut out = Vec::new();
    place(change, half_way(origin), &[], &mut out);

    let mode_line = out
        .iter()
        .filter(|p| p.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .find(|p| (p.bounds.height - 20.0).abs() < 0.5)
        .expect("the outgoing picture is cut, so its mode line is its own patch");
    assert!(
        (mode_line.bounds.y - 430.0).abs() < 1.0,
        "the old mode line should ride the pane's edge to 430, not sit at {}",
        mode_line.bounds.y
    );
    assert!(
        (mode_line.content_origin.1 - 580.0).abs() < 1.0,
        "and be sampled from where it was in the old picture, not {}",
        mode_line.content_origin.1
    );

    // The patches tile the pane's rect with no gap: every row of the outgoing
    // picture is covered exactly once.
    let mut rows: Vec<(f32, f32)> = out
        .iter()
        .filter(|p| p.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .map(|p| (p.bounds.y, p.bounds.y + p.bounds.height))
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.dedup();
    assert_eq!(rows.first().expect("at least one patch").0, 0.0);
    assert_eq!(rows.last().expect("at least one patch").1, 450.0);
    for pair in rows.windows(2) {
        assert_eq!(
            pair[0].1, pair[1].0,
            "gap between outgoing patches: {rows:?}"
        );
    }
}

#[test]
fn a_narrowing_panes_right_edge_chrome_travels_with_the_divider() {
    // `C-x 3`: the left window keeps its height and halves its width. Its right
    // fringe, right scroll bar and right divider all sit at the right edge, so
    // they have somewhere to go — and blitted whole they were clipped away at
    // the old edge while their replacements dissolved in at the new one.
    //
    // 1200x600 halving in width, with 8px of left chrome and 24px of right
    // (fringe plus divider). At the midpoint the pane covers 900, so the right
    // chrome should be at 876 — not 1176 where it started, nor 576 where it
    // ends.
    let origin = origin();
    let change = PaneChange::Persisted {
        window: live(1),
        from: rect(0.0, 0.0, 1200.0, 600.0),
        source: Some(rect(0.0, 0.0, 1200.0, 600.0)),
        to: rect(0.0, 0.0, 600.0, 600.0),
        insets: ChromeInsets::for_test(0.0, 0.0, 8.0, 24.0),
    };
    let mut out = Vec::new();
    place(change, half_way(origin), &[], &mut out);

    let right_chrome = out
        .iter()
        .filter(|p| p.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .find(|p| (p.bounds.width - 24.0).abs() < 0.5)
        .expect("the right edge chrome is its own patch");
    assert!(
        (right_chrome.bounds.x - 876.0).abs() < 1.0,
        "the old right chrome should ride the divider to 876, not sit at {}",
        right_chrome.bounds.x
    );
    assert!(
        (right_chrome.content_origin.0 - 1176.0).abs() < 1.0,
        "and be sampled from where it was, not {}",
        right_chrome.content_origin.0
    );

    // The left chrome does not move: its edge is not the one travelling.
    let left_chrome = out
        .iter()
        .filter(|p| p.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .find(|p| (p.bounds.width - 8.0).abs() < 0.5 && p.bounds.x < 1.0)
        .expect("the left edge chrome is its own patch");
    assert_eq!(left_chrome.content_origin.0, 0.0);

    // And the columns still tile the pane's rect exactly.
    let mut columns: Vec<(f32, f32)> = out
        .iter()
        .filter(|p| p.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .map(|p| (p.bounds.x, p.bounds.x + p.bounds.width))
        .collect();
    columns.sort_by(|a, b| a.0.total_cmp(&b.0));
    columns.dedup();
    assert_eq!(columns.first().expect("a patch").0, 0.0);
    assert_eq!(columns.last().expect("a patch").1, 900.0);
    for pair in columns.windows(2) {
        assert_eq!(pair[0].1, pair[1].0, "gap between columns: {columns:?}");
    }
}

#[test]
fn a_vertical_split_keeps_the_old_mode_line_on_the_moving_edge() {
    // `C-x 2`. The first frame is still one window: the new window has not
    // started to fade in, and the old picture covers the whole frame, so no
    // mode line is parked at the settled middle. As the top window shrinks,
    // its old picture stays opaque on the current rect, which still reaches
    // past the settled edge. The new window scales inside the ground the top
    // window has given up, flush with that moving edge, and fades in.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 800.0, 300.0)),
        window(2, rect(0.0, 300.0, 800.0, 300.0)),
    ];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    let start = morph.sample(frame_at(origin, 0), grid());
    assert!(
        start.panes.iter().all(|pane| pane.window != live(2)),
        "the new window is not drawn on the first frame"
    );
    let start_cover = start
        .panes
        .iter()
        .filter(|pane| {
            pane.window == live(1) && pane.source == neomacs_renderer_wgpu::PaneSource::Previous
        })
        .map(|pane| pane.bounds.y + pane.bounds.height)
        .fold(0.0, f32::max);
    assert!(
        (start_cover - 600.0).abs() < 1.0,
        "the first frame is still the full old window, not a top half: {start_cover}"
    );

    let sample = morph.sample(frame_at(origin, 20), grid());
    assert!(
        sample.pane_blits().iter().all(|blit| {
            if blit.source == neomacs_renderer_wgpu::PaneSource::Destination
                && (blit.opacity - 1.0).abs() > 1e-6
            {
                (blit.opacity - 0.2).abs() < 1e-3
            } else {
                (blit.opacity - 1.0).abs() < 1e-6
            }
        }),
        "the window that stays stays opaque; the pop-in fades in"
    );
    let cover = sample
        .panes
        .iter()
        .filter(|pane| {
            pane.window == live(1) && pane.source == neomacs_renderer_wgpu::PaneSource::Previous
        })
        .map(|pane| pane.bounds.y + pane.bounds.height)
        .fold(0.0, f32::max);
    // Progress 0.2 of 600→300 is height 540, past the settled mode line at 300.
    assert!(
        cover > 300.0 + 1.0,
        "the old picture must still cover past the settled middle, not stop at {cover}"
    );
    let entering = placed(&sample, 2);
    // The gap is the bottom 60px. Scale 0.2 of 800×300, width centered,
    // top flush with the shrinking window: (320, 540, 160, 60).
    assert!(
        (entering.bounds.x - 320.0).abs() < 1.0
            && (entering.bounds.y - 540.0).abs() < 1.0
            && (entering.bounds.width - 160.0).abs() < 1.0
            && (entering.bounds.height - 60.0).abs() < 1.0,
        "the new window must meet the moving edge, not cover it: {:?}",
        entering.bounds
    );
    assert!(
        (entering.bounds.y - cover).abs() < 1e-3,
        "the new window overlaps the one that is shrinking: card at {}, cover {}",
        entering.bounds.y,
        cover
    );
    assert!((entering.opacity - 0.2).abs() < 1e-3);
}

fn at_progress(progress: f32) -> MotionSample {
    MotionSample {
        progress,
        content_mix: neomacs_display_protocol::motion_spec::UnitInterval::clamp(progress),
        rate: 0.0,
        finished: progress >= 1.0,
    }
}

#[test]
fn a_split_pins_both_mode_lines_to_the_edges_they_belong_to() {
    // The old mode line is the shrinking window's bottom border. On the first
    // sample it is still on the floor. Partway through it rides the rising
    // edge, and it is not drawn at the settled middle while the box is still
    // tall. The opening window is a pop-in fitted in the gap: at one fifth
    // of the way the gap is the bottom 60px, the card is 0.2 of its finished
    // size with its top on that seam, and the gap is the mat the border and
    // shadow are clipped to.
    let insets = ChromeInsets::for_test(0.0, 20.0, 0.0, 0.0);
    let shrinking = PaneChange::Persisted {
        window: live(1),
        from: rect(0.0, 0.0, 800.0, 600.0),
        source: Some(rect(0.0, 0.0, 800.0, 600.0)),
        to: rect(0.0, 0.0, 800.0, 300.0),
        insets,
    };
    let entering = PaneChange::Entered {
        window: live(2),
        to: rect(0.0, 300.0, 800.0, 300.0),
        insets,
        resume: 0.0,
    };

    let mut first = Vec::new();
    place(shrinking, at_progress(0.0), &[], &mut first);
    let cover = first
        .iter()
        .filter(|pane| pane.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .map(|pane| pane.bounds.y + pane.bounds.height)
        .fold(0.0, f32::max);
    assert!(
        (cover - 600.0).abs() < 1.0,
        "frame one still fills the window"
    );
    assert!(
        first
            .iter()
            .filter(|pane| pane.source == neomacs_renderer_wgpu::PaneSource::Previous)
            .all(|pane| pane.bounds.y + pane.bounds.height > 300.0 || pane.bounds.y >= 300.0),
        "no old-picture band ends on the settled middle"
    );
    let mut born = Vec::new();
    let full_gap = VacatedStrip {
        bounds: rect(0.0, 300.0, 800.0, 300.0),
        axis: StripAxis::Vertical,
        edge: VacatedEdge::Trailing,
        destination_edge: 300.0,
    };
    place(entering, at_progress(0.0), &[full_gap], &mut born);
    assert!(born.is_empty(), "a zero-height gap draws nothing");

    // Progress 0.2: the top window is 540px tall, so its mode line is at 520,
    // not at 280 where it will settle. The gap is the bottom 60px.
    let mut moving = Vec::new();
    place(shrinking, at_progress(0.2), &[], &mut moving);
    let mode_line = moving
        .iter()
        .filter(|pane| pane.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .find(|pane| (pane.bounds.height - 20.0).abs() < 0.5)
        .expect("the old mode line is its own patch");
    assert!(
        (mode_line.bounds.y - 520.0).abs() < 1.0,
        "rode to {}",
        mode_line.bounds.y
    );

    let strip = VacatedStrip {
        bounds: rect(0.0, 300.0, 800.0, 240.0),
        axis: StripAxis::Vertical,
        edge: VacatedEdge::Trailing,
        destination_edge: 300.0,
    };
    let mut gap = Vec::new();
    place(entering, at_progress(0.2), &[strip], &mut gap);
    assert_eq!(
        gap.len(),
        1,
        "the opening window is one picture, not chrome bands"
    );
    let opening = &gap[0];
    assert!(
        (opening.bounds.x - 320.0).abs() < 1.0
            && (opening.bounds.y - 540.0).abs() < 1.0
            && (opening.bounds.width - 160.0).abs() < 1.0
            && (opening.bounds.height - 60.0).abs() < 1.0,
        "0.2 of 800×300, flush with the gap at y=540: {:?}",
        opening.bounds
    );
    assert!(
        (opening.opacity - 0.2).abs() < 1e-3,
        "fades in with the clock"
    );
    assert_eq!(
        opening.sample_size,
        Some((800.0, 300.0)),
        "the scaled rect shows the whole finished window"
    );
    assert_eq!(
        opening.mat,
        Some(rect(0.0, 540.0, 800.0, 60.0)),
        "the gap is what the border and shadow are clipped to"
    );
    assert!(
        gap.iter()
            .all(|pane| pane.source == neomacs_renderer_wgpu::PaneSource::Destination)
    );
}

#[test]
fn every_placement_lands_on_a_device_pixel_without_opening_the_seam() {
    // Two properties that pull against each other.
    //
    // A morph lerps rects as floats, so an edge lands mid-texel on almost every
    // frame. The pass draws 1:1 -- no magnification -- but the snapshot is
    // sampled through a linear filter, so a fractional offset still resamples
    // already-rasterized glyphs, at a phase that walks frame to frame. Text
    // softens for the whole motion.
    //
    // The obvious fix reintroduces a worse bug: rounding `x` and `width`
    // independently makes two tiled neighbours disagree about their shared
    // edge by a pixel, which is the reported swayfx and Hyprland symptom.
    // Rounding *edges* is what keeps them flush, because adjacent panes share
    // an edge value and so round to the same number.
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    for scale in [1.0, 1.5, 2.0] {
        let grid = PixelGrid::new(scale);
        for ms in [7, 33, 61, 88] {
            let sample = morph.sample(frame_at(origin, ms), grid);
            for placement in &sample.panes {
                for edge in [
                    placement.bounds.x,
                    placement.bounds.x + placement.bounds.width,
                    placement.painted.x,
                    placement.painted.x + placement.painted.width,
                    placement.content_origin.0,
                ] {
                    let device = edge * scale as f32;
                    assert!(
                        (device - device.round()).abs() < 1e-3,
                        "edge {edge} is {device} device px at scale {scale}, off the grid"
                    );
                }
            }

            // The shrinking window still tiles with itself: its old picture
            // covers the box it occupies. The window that is opening meets
            // that same edge, so the two do not overlap.
            let shrinking = placed(&sample, 1);
            let cover_right = sample
                .panes
                .iter()
                .filter(|pane| {
                    pane.window == live(1)
                        && pane.source == neomacs_renderer_wgpu::PaneSource::Previous
                })
                .map(|pane| pane.bounds.x + pane.bounds.width)
                .fold(0.0, f32::max);
            assert!(
                (cover_right - (shrinking.bounds.x + shrinking.bounds.width)).abs() < 1e-3,
                "the old picture stopped short of the shrinking window at {ms}ms, scale {scale}"
            );
            let entering = placed(&sample, 2);
            let progress = ms as f32 / 100.0;
            // The gap is narrower than a half-size card for the whole split,
            // so the card is exactly as wide as the ground given up.
            let seam = 800.0 + (400.0 - 800.0) * progress;
            let width = 800.0 - seam;
            let height = 600.0 * progress;
            assert!(
                (entering.bounds.x - cover_right).abs() < 1e-3
                    && (entering.bounds.width - width).abs() < 1.0
                    && (entering.bounds.height - height).abs() < 1.0
                    && entering.bounds.x + entering.bounds.width <= 800.0 + 1e-3,
                "the new window overlaps the shrinking one at {ms}ms: {:?} \
                 against the edge at {cover_right}",
                entering.bounds
            );
        }
    }
}

#[test]
fn an_entering_pane_grows_in_the_gap_the_divider_opens() {
    // `C-x 3`. The new window scales on both axes inside the ground the
    // left window has given up. Its left edge is the divider.
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    let start = morph.sample(frame_at(origin, 0), grid());
    assert!(
        start.panes.iter().all(|pane| pane.window != live(2)),
        "at the first instant the pop-in is fully transparent"
    );

    // At 50ms the gap is the right 200px, so the card is 200×300 and its
    // left edge is the divider at 600. At 100ms it has filled the slot
    // and the border is gone.
    for (ms, left, width, top, height, cradled, opacity) in [
        (50, 600.0, 200.0, 150.0, 300.0, true, 0.5),
        (100, 400.0, 400.0, 0.0, 600.0, false, 1.0),
    ] {
        let sample = morph.sample(frame_at(origin, ms), grid());
        let entering = placed(&sample, 2);
        assert!(
            (entering.bounds.x - left).abs() < 1.0
                && (entering.bounds.width - width).abs() < 1.0
                && (entering.bounds.y - top).abs() < 1.0
                && (entering.bounds.height - height).abs() < 1.0,
            "at {ms}ms the pop-in was {:?}, expected {left},{top} {width}×{height}",
            entering.bounds
        );
        assert_eq!(
            entering.mat.is_some(),
            cradled,
            "the border stays only while the window is still opening"
        );
        assert!(
            (entering.opacity - opacity).abs() < 1e-3,
            "opacity {} at {ms}ms",
            entering.opacity
        );
    }

    let sample = morph.sample(frame_at(origin, 50), grid());
    let shrinking = placed(&sample, 1);
    let entering = placed(&sample, 2);
    let seam = shrinking.bounds.x + shrinking.bounds.width;
    assert!(
        (seam - 600.0).abs() < 1.0,
        "the window that stays still meets the divider at 600"
    );
    assert!(
        (entering.bounds.x - seam).abs() < 1e-3,
        "the new window covers the left one: card at {}, divider at {seam}",
        entering.bounds.x
    );
    assert_eq!(
        entering.mat,
        Some(rect(600.0, 0.0, 200.0, 600.0)),
        "the shadow is clipped to the gap, not to the finished slot"
    );
}

#[test]
fn an_entering_pane_with_no_retreating_neighbour_stays_centered_on_its_slot() {
    // No strip overlaps the slot, so there is no seam to meet. The card is
    // the half-size pop-in centered on the finished window.
    let entering = PaneChange::Entered {
        window: live(2),
        to: rect(400.0, 0.0, 400.0, 600.0),
        insets: ChromeInsets::default(),
        resume: 0.0,
    };
    let mut drawn = Vec::new();
    place(entering, at_progress(0.5), &[], &mut drawn);
    let card = &drawn[0];
    assert!(
        (card.bounds.x - 450.0).abs() < 1.0
            && (card.bounds.y - 75.0).abs() < 1.0
            && (card.bounds.width - 300.0).abs() < 1.0
            && (card.bounds.height - 450.0).abs() < 1.0,
        "a window with no neighbour still pops in around its slot: {:?}",
        card.bounds
    );
    assert_eq!(card.mat, Some(rect(400.0, 0.0, 400.0, 600.0)));
    assert!((card.opacity - 0.5).abs() < 1e-3);
}

// =======================================================================
// The projection and the pixels come from one place
// =======================================================================

#[test]
fn the_projection_maps_a_surface_point_back_to_the_content_under_it() {
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(400.0, 0.0, 400.0, 600.0))];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    // Halfway: the pane spans x ∈ [200, 800) while showing content from 400.
    let sample = morph.sample(frame_at(origin, 50), grid());
    let presentation = neomacs_display_protocol::PresentationId::new(3);
    let projection = sample.projection(presentation);

    let surface = neomacs_display_protocol::GeometryPoint::<
        neomacs_display_protocol::RootSurfaceSpace,
        neomacs_display_protocol::LogicalPixels,
    >::from_px(260.0, 10.0)
    .expect("a finite point");
    let mapped = projection.map(surface).expect("a mapped point");
    assert!(
        (mapped.x() - 460.0).abs() < 1e-3,
        "60px into a pane whose content starts at 400"
    );
}

#[test]
fn an_overshooting_pane_never_gets_a_negative_extent_or_a_strip_it_is_not_owed() {
    // Overshoot is not hypothetical and does not need a spring: a motion that
    // is interrupted and resumed carries its entry rate in, and the tween bump
    // peaks around progress 1.3. Two things break past 1.0, and neither is
    // visible at rest, so both are asserted at an explicit sample.
    let motion = MotionSample {
        progress: 1.3,
        content_mix: neomacs_display_protocol::motion_spec::UnitInterval::clamp(1.0),
        rate: 0.0,
        finished: false,
    };

    // A pane that GROWS must never emit a vacated strip. The guard used to read
    // the instantaneous width, so past 1.0 a growing pane briefly measured
    // wider than its destination and published an opaque slab of stale
    // pre-change pixels -- drawn last, over the neighbour it had just uncovered.
    let mut grew = Vec::new();
    place(
        PaneChange::Persisted {
            window: live(1),
            from: rect(0.0, 0.0, 400.0, 600.0),
            source: Some(rect(0.0, 0.0, 400.0, 600.0)),
            to: rect(0.0, 0.0, 800.0, 600.0),
            insets: ChromeInsets::default(),
        },
        motion,
        &[],
        &mut grew,
    );
    // The old picture is fitted onto the current rect. What must not exist is
    // old picture drawn past the destination: a growing pane never earns a
    // vacated strip.
    for placement in &grew {
        if placement.source != neomacs_renderer_wgpu::PaneSource::Previous {
            continue;
        }
        assert!(
            placement.bounds.x + placement.bounds.width <= 800.0 + 1e-3,
            "a growing pane was handed a vacated strip: {:?}",
            placement.bounds
        );
    }

    // A pane collapsing to near nothing must not invert. A negative extent is
    // rejected by `GeometryRect::new`, which drops the pane from the projection
    // and silently falls the hit test back to identity -- the exact
    // render/hit-test divergence the projection exists to prevent.
    let mut shrank = Vec::new();
    place(
        PaneChange::Persisted {
            window: live(1),
            from: rect(0.0, 0.0, 600.0, 600.0),
            source: Some(rect(0.0, 0.0, 600.0, 600.0)),
            to: rect(0.0, 0.0, 20.0, 600.0),
            insets: ChromeInsets::default(),
        },
        motion,
        &[],
        &mut shrank,
    );
    for placement in &shrank {
        assert!(
            placement.bounds.width >= 0.0 && placement.bounds.height >= 0.0,
            "inverted rect {:?}",
            placement.bounds
        );
        assert!(
            placement.painted.width >= 0.0 && placement.painted.height >= 0.0,
            "inverted painted rect {:?}",
            placement.painted
        );
    }
}

#[test]
fn a_click_on_the_area_a_pane_has_not_given_up_does_not_resolve_off_the_frame() {
    // The visible picture over the ground not yet given up is the old one,
    // and a click there does not name a place in the destination. The
    // projection is built from the destination underlayer only. Including
    // the old picture would translate a click by the pane's whole travel
    // and land it off the frame.
    //
    // 800x600 at x=0 becoming 400x600 at x=400. Halfway the box is
    // [200, 800). The destination underlayer paints [200, 600); a click at
    // 700 is over the old picture and maps by identity.
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(400.0, 0.0, 400.0, 600.0))];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let sample = morph.sample(frame_at(origin, 50), grid());
    let projection = sample.projection(neomacs_display_protocol::PresentationId::new(3));

    let surface = neomacs_display_protocol::GeometryPoint::<
        neomacs_display_protocol::RootSurfaceSpace,
        neomacs_display_protocol::LogicalPixels,
    >::from_px(700.0, 10.0)
    .expect("a finite point");
    let mapped = projection.map(surface).expect("a mapped point");
    assert!(
        mapped.x() <= 800.0,
        "a click at 700 on an 800px frame resolved to {}",
        mapped.x()
    );
    // It is over the old picture, which names no position in the destination,
    // so the destination's own layout answers: identity.
    assert!(
        (mapped.x() - 700.0).abs() < 1e-3,
        "resolved to {}",
        mapped.x()
    );
}

#[test]
fn at_rest_the_projection_is_the_identity_the_settled_frame_would_use() {
    // The last frame of a morph and the first settled frame after it must
    // answer a click identically, or a hit would shift by a pixel exactly as
    // the motion ended.
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(400.0, 0.0, 400.0, 600.0))];
    let origin = origin();
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let presentation = neomacs_display_protocol::PresentationId::new(3);
    let projection = morph
        .sample(frame_at(origin, 100), grid())
        .projection(presentation);

    let surface = neomacs_display_protocol::GeometryPoint::<
        neomacs_display_protocol::RootSurfaceSpace,
        neomacs_display_protocol::LogicalPixels,
    >::from_px(500.0, 10.0)
    .expect("a finite point");
    let mapped = projection.map(surface).expect("a mapped point");
    assert!((mapped.x() - 500.0).abs() < 1e-3);
    assert!((mapped.y() - 10.0).abs() < 1e-3);
}

// =======================================================================
// The compositor path: install, sample, settle
// =======================================================================

fn empty_render() -> crate::render_thread::frame_windows::GuiFrameRenderState {
    crate::render_thread::frame_windows::GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    )
}

/// Install a presentation whose panes are `windows`, measuring the morph
/// against whatever is already retained.
fn install(
    render: &mut crate::render_thread::frame_windows::GuiFrameRenderState,
    windows: &[WindowInfo],
    at: EventTime,
) {
    let mut frame = crate::core::frame_glyphs::FrameGlyphBuffer::with_size(800.0, 600.0);
    frame.presentation_id = neomacs_display_protocol::PresentationId::new(1);
    frame.window_infos = windows.to_vec();
    render.measure_pane_layout(Some(&frame), at);
    render.compositor.current_frame = Some(frame);
    // Composed, so the next install measures against this one. See the note on
    // `FrameCompositor::baseline`.
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
}

#[test]
fn a_split_installs_a_morph_that_settles_and_is_dropped() {
    let mut render = empty_render();
    render.compositor.pane_motion = linear_100ms();
    let origin = origin();

    install(
        &mut render,
        &[window(1, rect(0.0, 0.0, 800.0, 600.0))],
        origin,
    );
    assert!(
        !render.compositor.layout.wants_frames(),
        "the first install has no previous layout to have moved from"
    );

    install(
        &mut render,
        &[
            window(1, rect(0.0, 0.0, 400.0, 600.0)),
            window(2, rect(400.0, 0.0, 400.0, 600.0)),
        ],
        origin,
    );
    assert!(render.compositor.layout.wants_frames());

    // Mid-motion: two placements, and a projection that is not the identity.
    let blits = render
        .sample_pane_layout(
            &crate::render_thread::render_pass::surface::SurfaceAcquired::for_test(),
            frame_at(origin, 50),
            grid(),
        )
        .blits;
    // Three: the old picture fitted onto window 1's current rect, window 1's
    // destination underlayer, and window 2 sized to the gap. No crossfade band.
    assert_eq!(blits.len(), 3);
    assert!(render.compositor.layout.wants_frames(), "still travelling");

    // The last frame still draws the panes — at their destination — and only
    // then is the morph dropped, so nothing is left to re-arm on the next pass.
    let blits = render
        .sample_pane_layout(
            &crate::render_thread::render_pass::surface::SurfaceAcquired::for_test(),
            frame_at(origin, 100),
            grid(),
        )
        .blits;
    assert_eq!(blits.len(), 3);
    assert!(!render.compositor.layout.wants_frames(), "settled");

    assert!(
        render
            .sample_pane_layout(
                &crate::render_thread::render_pass::surface::SurfaceAcquired::for_test(),
                frame_at(origin, 150),
                grid()
            )
            .blits
            .is_empty(),
        "a settled frame composes the ordinary way, with no offscreen"
    );
}

#[test]
fn a_disabled_policy_installs_no_morph_at_all() {
    // Not merely a faster path: with no morph there is no offscreen, no
    // per-pane blit, and the pass composes exactly as it did before the
    // feature existed.
    let mut render = empty_render();
    render.compositor.pane_motion = LayoutMotionSpec::INSTANT;
    let origin = origin();
    install(
        &mut render,
        &[window(1, rect(0.0, 0.0, 800.0, 600.0))],
        origin,
    );
    install(
        &mut render,
        &[window(1, rect(0.0, 0.0, 400.0, 600.0))],
        origin,
    );
    assert!(!render.compositor.layout.wants_frames());
    assert!(
        render
            .sample_pane_layout(
                &crate::render_thread::render_pass::surface::SurfaceAcquired::for_test(),
                frame_at(origin, 0),
                grid()
            )
            .blits
            .is_empty()
    );
}

#[test]
fn the_settled_projection_replaces_the_morphs_on_the_last_frame() {
    // The last frame of a motion and the first frame after it must resolve a
    // click to the same place; a one-pixel shift exactly as the motion ended
    // would be maddening to diagnose from a bug report.
    let mut render = empty_render();
    render.compositor.pane_motion = linear_100ms();
    let origin = origin();
    install(
        &mut render,
        &[window(1, rect(0.0, 0.0, 800.0, 600.0))],
        origin,
    );
    install(
        &mut render,
        &[window(1, rect(400.0, 0.0, 400.0, 600.0))],
        origin,
    );

    let surface = neomacs_display_protocol::GeometryPoint::<
        neomacs_display_protocol::RootSurfaceSpace,
        neomacs_display_protocol::LogicalPixels,
    >::from_px(500.0, 10.0)
    .expect("a finite point");

    let composition = render.sample_pane_layout(
        &crate::render_thread::render_pass::surface::SurfaceAcquired::for_test(),
        frame_at(origin, 100),
        grid(),
    );
    render.publish_submitted_projection(composition.projection);
    let after_last_frame = render
        .compositor
        .interaction
        .as_ref()
        .expect("a projection")
        .map(surface)
        .expect("a mapped point");
    assert!((after_last_frame.x() - 500.0).abs() < 1e-3);
}

// =======================================================================
// Interruption: a layout change arriving mid-motion
// =======================================================================

#[test]
fn a_layout_arriving_mid_motion_carries_the_panes_on_from_where_they_are() {
    // The defect this replaces: the morph was rebuilt from the *committed*
    // layout, which is the destination the old motion was still travelling
    // toward. Every pane snapped forward to a rect it had not reached, then
    // animated away from it — a jump in the wrong direction, mid-animation.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 400.0, 600.0))];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    // Halfway: the pane is 600 wide.
    let midpoint = placed(&morph.sample(frame_at(origin, 50), grid()), 1)
        .bounds
        .width;
    assert!((midpoint - 600.0).abs() < 1e-3);

    // A second layout change arrives, wanting 200 wide.
    let retargeted = [window(1, rect(0.0, 0.0, 200.0, 600.0))];
    morph.retarget(
        &retargeted,
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );

    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the retarget still has ground to cover");
    let resumed = placed(&spliced.sample(frame_at(origin, 50), grid()), 1)
        .bounds
        .width;
    assert!(
        (resumed - midpoint).abs() < 1e-3,
        "the spliced motion must start at the width the panes actually had \
         ({midpoint}), not at the committed 400: got {resumed}"
    );
}

#[test]
fn a_spliced_motion_does_not_stall_at_the_splice() {
    // Restarting from rest is visible as a hitch: the panes are travelling,
    // then stop dead for a frame, then accelerate again. The entry rate is
    // what carries the speed across.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 400.0, 600.0))];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let at_splice = morph.sample(frame_at(origin, 50), grid());
    assert!(
        at_splice.motion.rate > 0.0,
        "the motion is moving before it is cut"
    );

    morph.retarget(
        &[window(1, rect(0.0, 0.0, 200.0, 600.0))],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("a spliced morph");
    let just_after = spliced.sample(frame_at(origin, 51), grid());
    assert!(
        just_after.motion.rate > 0.0,
        "the spliced motion left the splice already moving, rather than from rest"
    );
}

#[test]
fn a_retarget_to_where_the_panes_already_are_ends_the_motion() {
    // Not every interruption has ground left to cover. A layout that matches
    // where the panes have arrived should finish, not start a zero-length
    // motion that still asks for frames.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 400.0, 600.0))];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    // Let it arrive, then retarget to the destination it already reached.
    morph.retarget(
        &after,
        linear_100ms(),
        origin.plus(Duration::from_millis(100)),
    );
    assert!(morph.has_pending_retarget());
    assert!(
        morph.spliced(frame_at(origin, 100)).is_none(),
        "nothing left to animate"
    );
}

#[test]
fn a_window_the_new_layout_drops_keeps_the_position_it_had_reached() {
    // Its record must not come from a presentation two commits old, or step 8
    // will fade it out from somewhere it never was.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let after = [
        window(1, rect(0.0, 0.0, 200.0, 600.0)),
        window(2, rect(200.0, 0.0, 600.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let travelled = placed(&morph.sample(frame_at(origin, 50), grid()), 2).bounds;

    morph.retarget(
        &[window(1, rect(0.0, 0.0, 800.0, 600.0))],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("a spliced morph");
    let exited = spliced
        .changes()
        .find(|change| matches!(change, PaneChange::Exited { window, .. } if *window == live(2)))
        .expect("window 2 is recorded as leaving");
    assert!(
        matches!(
            exited,
            PaneChange::Exited { from, source, .. }
                if (from.x - travelled.x).abs() < 1e-3
                    && (source.x - 400.0).abs() < 1e-3
                    && (source.width - 400.0).abs() < 1e-3
        ),
        "the card starts where the pane had travelled, and samples the original patch: {exited:?}"
    );
    let leaving = departing(&spliced.sample(frame_at(origin, 50), grid()), 2);
    assert_eq!(leaving.content_origin, (400.0, 0.0));
    assert_eq!(leaving.sample_size, Some((400.0, 600.0)));
    assert!(
        (leaving.bounds.width - 400.0).abs() < 1.0,
        "the close keeps the fitted width, not the grown box: {:?}",
        leaving.bounds
    );
}

#[test]
fn a_dropped_opening_card_does_not_sample_its_neighbour() {
    // The new window is not in the pinned picture. Closing it from the gap
    // would fade in the neighbour's old pixels.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    morph.retarget(
        &[window(1, rect(0.0, 0.0, 800.0, 600.0))],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the survivor is still travelling");
    assert!(
        spliced.changes().all(
            |change| !matches!(change, PaneChange::Exited { window, .. } if window == live(2))
        ),
        "an opening card that is dropped does not become a close"
    );
    assert!(
        spliced
            .sample(frame_at(origin, 50), grid())
            .panes
            .iter()
            .all(|pane| pane.window != live(2)),
        "the dropped card draws nothing from the pinned picture"
    );
}

#[test]
fn a_resizing_pane_closes_from_the_picture_already_fitted() {
    // Halfway, A is 600px wide and shows 600px of its original 800px picture
    // at natural scale. Deleting it must not squash all 800px into that box
    // on the first close frame.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 800.0, 600.0)),
        window(2, rect(800.0, 0.0, 400.0, 600.0)),
    ];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 800.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    morph.retarget(
        &[window(2, rect(0.0, 0.0, 1200.0, 600.0))],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the survivor is still travelling");
    let leaving = departing(&spliced.sample(frame_at(origin, 50), grid()), 1);
    assert!(
        (leaving.bounds.width - 600.0).abs() < 1.0
            && leaving.content_origin.0.abs() < 1.0
            && leaving.sample_size == Some((600.0, 600.0)),
        "the close starts from the fitted 600px, not the original 800: {:?} sample {:?}",
        leaving.bounds,
        leaving.sample_size
    );
}

#[test]
fn a_retarget_onto_the_current_boxes_keeps_the_opening_card() {
    // Halfway through C-x 3 the new window is still scaling. A layout that
    // puts the survivor where it already is used to settle the morph, and
    // the card jumped to full size on the next frame.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let card = placed(&morph.sample(frame_at(origin, 50), grid()), 2);
    // The divider is halfway, at 600. The new layout leaves it there: the
    // left window is already that size, and the right slot is the gap.
    morph.retarget(
        &[
            window(1, rect(0.0, 0.0, 600.0, 600.0)),
            window(2, rect(600.0, 0.0, 200.0, 600.0)),
        ],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the opening card is still scaling");
    assert!(
        spliced.changes().any(|change| matches!(
            change,
            PaneChange::Entered { window, resume, .. }
                if window == live(2) && (resume - 0.5).abs() < 1e-3
        )),
        "the card keeps the mix it had reached"
    );
    let carried = placed(&spliced.sample(frame_at(origin, 50), grid()), 2);
    assert!(
        (carried.opacity - card.opacity).abs() < 1e-3
            && carried.bounds.x >= 599.0
            && carried.bounds.x + carried.bounds.width <= 801.0
            && carried.bounds.width < 200.0,
        "the card stays inside its slot at the old mix {:?}, not {:?}",
        card,
        carried
    );
}

#[test]
fn a_card_only_morph_covers_the_opening_slot_with_paper() {
    // The backdrop is the finished frame. The slot is 200×600 and the card
    // is smaller, so the settled window would show around it. The cover is
    // the slot. The window that did not move is not covered, and a click in
    // the margin falls through.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let moving = morph.sample(frame_at(origin, 50), grid());
    assert!(
        slot_covers(&moving).is_empty(),
        "a neighbour that is still moving covers the slot itself: {:?}",
        slot_covers(&moving)
    );
    morph.retarget(
        &[
            window(1, rect(0.0, 0.0, 600.0, 600.0)),
            window(2, rect(600.0, 0.0, 200.0, 600.0)),
        ],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the opening card is still scaling");
    let sample = spliced.sample(frame_at(origin, 50), grid());
    let covers = slot_covers(&sample);
    assert_eq!(covers.len(), 1, "the slot is covered once: {covers:?}");
    let cover = covers[0];
    assert_eq!(cover.window, live(2));
    assert_eq!(cover.bounds, rect(600.0, 0.0, 200.0, 600.0));
    assert_eq!(cover.mat, Some(rect(600.0, 0.0, 200.0, 600.0)));
    assert_eq!(cover.opacity, 1.0);
    let card = placed(&sample, 2);
    assert!(
        card.bounds.y > 5.0,
        "the card is inset from the top of the slot: {:?}",
        card.bounds
    );
    let projection = sample.projection(neomacs_display_protocol::PresentationId::new(3));
    let margin = neomacs_display_protocol::GeometryPoint::<
        neomacs_display_protocol::RootSurfaceSpace,
        neomacs_display_protocol::LogicalPixels,
    >::from_px(700.0, 1.0)
    .expect("a finite point");
    let mapped = projection.map(margin).expect("the margin maps");
    assert!(
        (mapped.x() - 700.0).abs() < 1e-3 && (mapped.y() - 1.0).abs() < 1e-3,
        "a click beside the card falls through, not onto the paper: {} {}",
        mapped.x(),
        mapped.y()
    );
}

#[test]
fn a_card_only_cover_stops_where_a_still_window_overlaps_the_slot() {
    // The new slot still crosses the window that did not move. The paper
    // is the rest of the slot. That window stays in the backdrop.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    morph.retarget(
        &[
            window(1, rect(0.0, 0.0, 600.0, 600.0)),
            window(2, rect(600.0, 0.0, 200.0, 600.0)),
        ],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let mut spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the opening card is still scaling");
    spliced.retarget(
        &[
            window(1, rect(0.0, 0.0, 600.0, 600.0)),
            window(2, rect(400.0, 0.0, 400.0, 600.0)),
        ],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let again = spliced
        .spliced(frame_at(origin, 50))
        .expect("the card is still scaling");
    let covers = slot_covers(&again.sample(frame_at(origin, 50), grid()));
    assert_eq!(
        covers.len(),
        1,
        "the uncovered part of the slot: {covers:?}"
    );
    assert_eq!(covers[0].bounds, rect(600.0, 0.0, 200.0, 600.0));
    let still = rect(0.0, 0.0, 600.0, 600.0);
    let overlap = intersection(covers[0].bounds, still);
    assert!(
        overlap.is_none_or(|rect| rect.width <= 0.5 || rect.height <= 0.5),
        "the still window is not covered: {overlap:?}"
    );
}

#[test]
fn a_retarget_onto_the_current_boxes_keeps_the_closing_card() {
    // A close that is already fading, and a survivor that the new layout
    // leaves where it is, is still a morph. Settling it deletes the card
    // with no fade.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 800.0, 600.0)),
        window(2, rect(800.0, 0.0, 400.0, 600.0)),
    ];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 800.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    morph.retarget(
        &[window(1, rect(0.0, 0.0, 200.0, 600.0))],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let mut spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the survivor is still travelling");
    let frame = frame_at(origin, 70);
    let sample = spliced.motion.sample(frame);
    let (from, to) = spliced
        .changes()
        .find_map(|change| match change {
            PaneChange::Persisted {
                window, from, to, ..
            } if window == live(1) => Some((from, to)),
            _ => None,
        })
        .expect("the survivor is still moving");
    let t = sample.progress;
    let here = rect(
        from.x + (to.x - from.x) * t,
        from.y + (to.y - from.y) * t,
        (from.width + (to.width - from.width) * t).max(0.0),
        (from.height + (to.height - from.height) * t).max(0.0),
    );
    let reached = spliced
        .changes()
        .find_map(|change| match change {
            PaneChange::Exited { window, resume, .. } if window == live(2) => {
                Some(shown_mix(resume, sample.content_mix.get()))
            }
            _ => None,
        })
        .expect("window 2 is closing");
    assert!(
        reached > 0.05 && reached < POPIN_ARRIVED,
        "the close has started and has not arrived: {reached}"
    );
    spliced.retarget(
        &[window(1, here)],
        linear_100ms(),
        origin.plus(Duration::from_millis(70)),
    );
    let again = spliced.spliced(frame).expect("the close is still running");
    assert!(
        again.changes().any(|change| matches!(
            change,
            PaneChange::Exited { window, resume, .. }
                if window == live(2) && (resume - reached).abs() < 1e-4
        )),
        "the close keeps the mix {reached} it had reached"
    );
}

#[test]
fn a_closing_card_with_chrome_is_decorated_once() {
    // The fitted picture is a body and a mode line. Each of those used to
    // carry the slot, so the pass drew a border along the seam between them.
    let origin = origin();
    let home = rect(0.0, 0.0, 1200.0, 450.0);
    let change = PaneChange::Exited {
        window: live(1),
        from: home,
        source: rect(0.0, 0.0, 1200.0, 600.0),
        insets: ChromeInsets::for_test(0.0, 20.0, 0.0, 0.0),
        resume: 0.0,
    };
    let mut out = Vec::new();
    place(change, half_way(origin), &[], &mut out);
    let pictures: Vec<_> = out
        .iter()
        .filter(|pane| pane.sample_size != Some((0.0, 0.0)))
        .collect();
    assert!(
        pictures.len() >= 2,
        "the body and the mode line are separate patches: {pictures:?}"
    );
    assert!(
        pictures.iter().all(|pane| pane.mat.is_none()),
        "a fitted patch does not carry the card's border"
    );
    let envelopes: Vec<_> = out.iter().filter(|pane| pane.mat.is_some()).collect();
    assert_eq!(envelopes.len(), 1, "the card is decorated once");
    let envelope = envelopes[0];
    assert_eq!(envelope.sample_size, Some((0.0, 0.0)));
    assert_eq!(envelope.mat, Some(home));
    // Halfway closed is scale 0.75 of the 1200×450 home, about its center.
    assert!(
        (envelope.bounds.width - 900.0).abs() < 1.0
            && (envelope.bounds.height - 337.5).abs() < 1.0
            && (envelope.bounds.x - 150.0).abs() < 1.0,
        "the border follows the whole card, not one patch: {:?}",
        envelope.bounds
    );
    assert!(
        pictures
            .iter()
            .any(|pane| (pane.bounds.height - 15.0).abs() < 1.0),
        "the mode line is still its own patch, scaled with the card"
    );
}

#[test]
fn a_retarget_keeps_the_opening_card_at_the_scale_it_had_reached() {
    // Halfway through C-x 3 the new window is a 200×300 card in the right
    // 200px, half faded. A second layout that still moves the left window
    // used to turn that card into a box starting at the gap, so the picture
    // jumped to the gap at full opacity for the splice frame.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let before_splice = morph.sample(frame_at(origin, 50), grid());
    let card = placed(&before_splice, 2);
    assert!(
        (card.bounds.x - 600.0).abs() < 1.0
            && (card.bounds.y - 150.0).abs() < 1.0
            && (card.bounds.width - 200.0).abs() < 1.0
            && (card.bounds.height - 300.0).abs() < 1.0
            && (card.opacity - 0.5).abs() < 1e-3,
        "halfway the card is 200×300 at the seam, half faded: {:?} {}",
        card.bounds,
        card.opacity
    );

    morph.retarget(
        &[
            window(1, rect(0.0, 0.0, 300.0, 600.0)),
            window(2, rect(400.0, 0.0, 400.0, 600.0)),
        ],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the left window still has ground to cover");
    assert!(
        spliced.changes().any(|change| matches!(
            change,
            PaneChange::Entered { window, resume, .. }
                if window == live(2) && (resume - 0.5).abs() < 1e-3
        )),
        "the opening window stays a pop-in at the mix it had reached"
    );
    let carried = placed(&spliced.sample(frame_at(origin, 50), grid()), 2);
    assert!(
        (carried.bounds.x - card.bounds.x).abs() < 1.0
            && (carried.bounds.y - card.bounds.y).abs() < 1.0
            && (carried.bounds.width - card.bounds.width).abs() < 1.0
            && (carried.bounds.height - card.bounds.height).abs() < 1.0
            && (carried.opacity - card.opacity).abs() < 1e-3
            && carried.mat == card.mat,
        "the splice frame must keep the card {:?}, not snap to the gap: {:?} mat {:?}",
        card.bounds,
        carried.bounds,
        carried.mat
    );
}

#[test]
fn an_orthogonal_split_keeps_the_opening_card() {
    // Halfway through C-x 3 the right card sits in the gap. Splitting the
    // left window top and bottom publishes a bottom strip that overlaps the
    // right slot's lower-left corner. That strip is not above the right
    // window, so it must not raise the card's top to the frame bottom.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let card = placed(&morph.sample(frame_at(origin, 50), grid()), 2);
    morph.retarget(
        &[
            window(1, rect(0.0, 0.0, 400.0, 300.0)),
            window(3, rect(0.0, 300.0, 400.0, 300.0)),
            window(2, rect(400.0, 0.0, 400.0, 600.0)),
        ],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the left window still has ground to cover");
    let carried = placed(&spliced.sample(frame_at(origin, 50), grid()), 2);
    assert!(
        carried.bounds.width > 1.0
            && carried.bounds.height > 1.0
            && (carried.bounds.x - card.bounds.x).abs() < 1.0
            && (carried.bounds.y - card.bounds.y).abs() < 1.0
            && (carried.bounds.width - card.bounds.width).abs() < 1.0
            && (carried.bounds.height - card.bounds.height).abs() < 1.0
            && (carried.opacity - card.opacity).abs() < 1e-3,
        "the right card must stay {:?}, not vanish into a zero gap: {:?}",
        card.bounds,
        carried.bounds
    );
}

#[test]
fn an_orthogonal_split_of_the_top_window_keeps_the_opening_card() {
    // The mirror of the case above. Halfway through C-x 2 the bottom card
    // sits in the gap. Splitting the top window left and right must not let
    // the new vertical strip erase that card.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 800.0, 300.0)),
        window(2, rect(0.0, 300.0, 800.0, 300.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let card = placed(&morph.sample(frame_at(origin, 50), grid()), 2);
    morph.retarget(
        &[
            window(1, rect(0.0, 0.0, 400.0, 300.0)),
            window(3, rect(400.0, 0.0, 400.0, 300.0)),
            window(2, rect(0.0, 300.0, 800.0, 300.0)),
        ],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the top window still has ground to cover");
    let carried = placed(&spliced.sample(frame_at(origin, 50), grid()), 2);
    assert!(
        carried.bounds.width > 1.0
            && carried.bounds.height > 1.0
            && (carried.bounds.x - card.bounds.x).abs() < 1.0
            && (carried.bounds.y - card.bounds.y).abs() < 1.0
            && (carried.bounds.width - card.bounds.width).abs() < 1.0
            && (carried.bounds.height - card.bounds.height).abs() < 1.0
            && (carried.opacity - card.opacity).abs() < 1e-3,
        "the bottom card must stay {:?}, not vanish into a zero gap: {:?}",
        card.bounds,
        carried.bounds
    );
}

#[test]
fn a_growing_pane_that_has_not_reached_its_slot_stays_visible_across_a_splice() {
    // The pane grows and slides toward a slot it does not yet touch. Its
    // placement is the rect it occupies, which misses the destination, so
    // recording only placements drops it. The splice then starts it as a
    // fresh pop-in at mix 0, and that frame draws nothing.
    //
    // The screen rect at 20ms is x=80 width 160. The pinned picture still
    // holds the original 100px patch at x=0. Using the screen rect as that
    // patch would sample x=80..240.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 100.0, 600.0))];
    let after = [window(1, rect(400.0, 0.0, 400.0, 600.0))];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let before_splice = morph.sample(frame_at(origin, 20), grid());
    morph.retarget(
        &[window(1, rect(450.0, 0.0, 350.0, 600.0))],
        linear_100ms(),
        origin.plus(Duration::from_millis(20)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 20))
        .expect("the pane has not reached its slot");
    assert!(
        spliced.changes().any(|change| matches!(
            change,
            PaneChange::Persisted {
                window,
                from,
                source: Some(source),
                ..
            }
                if window == live(1)
                    && (from.x - 80.0).abs() < 1.0
                    && (from.width - 160.0).abs() < 1.0
                    && source.x.abs() < 1e-3
                    && (source.width - 100.0).abs() < 1e-3
        )),
        "the motion restarts on screen and keeps sampling the original patch"
    );
    let sample = spliced.sample(frame_at(origin, 20), grid());
    let previous: Vec<_> = sample
        .panes
        .iter()
        .filter(|pane| {
            pane.window == live(1)
                && pane.source == neomacs_renderer_wgpu::PaneSource::Previous
                && pane.bounds.width > 1.0
        })
        .copied()
        .collect();
    let earlier: Vec<_> = before_splice
        .panes
        .iter()
        .filter(|pane| {
            pane.window == live(1)
                && pane.source == neomacs_renderer_wgpu::PaneSource::Previous
                && pane.bounds.width > 1.0
        })
        .copied()
        .collect();
    assert!(
        !previous.is_empty() && previous.len() == earlier.len(),
        "the splice frame must still draw the old picture"
    );
    for (pane, prior) in previous.iter().zip(earlier.iter()) {
        assert!(
            (pane.bounds.x - prior.bounds.x).abs() < 1.0
                && (pane.bounds.width - prior.bounds.width).abs() < 1.0
                && (pane.content_origin.0 - prior.content_origin.0).abs() < 1.0
                && pane.content_origin.0.abs() < 1.0
                && (pane.bounds.x - 80.0).abs() < 1.0,
            "the old picture stays the x=0 patch drawn at x=80, not the screen rect: {:?} vs {:?}",
            pane.content_origin,
            pane.bounds
        );
    }
}

#[test]
fn a_resizing_pane_keeps_sampling_its_original_patch_across_a_splice() {
    // A pane that has a placement still used that placement's screen rect
    // as the source patch. At one fifth this window covers x=320..680, and
    // the pinned picture still has it at x=400..800.
    let origin = origin();
    let before = [window(1, rect(400.0, 0.0, 400.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 200.0, 600.0))];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let before_splice = morph.sample(frame_at(origin, 20), grid());
    morph.retarget(
        &[window(1, rect(50.0, 0.0, 150.0, 600.0))],
        linear_100ms(),
        origin.plus(Duration::from_millis(20)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 20))
        .expect("the pane is still travelling");
    let sample = spliced.sample(frame_at(origin, 20), grid());
    let previous = sample
        .panes
        .iter()
        .find(|pane| {
            pane.window == live(1) && pane.source == neomacs_renderer_wgpu::PaneSource::Previous
        })
        .expect("the old picture is still fitted onto the pane");
    let earlier = before_splice
        .panes
        .iter()
        .find(|pane| {
            pane.window == live(1) && pane.source == neomacs_renderer_wgpu::PaneSource::Previous
        })
        .expect("the pre-splice frame fitted the old picture");
    assert!(
        (previous.content_origin.0 - 400.0).abs() < 1.0
            && (previous.bounds.x - 320.0).abs() < 1.0
            && (previous.content_origin.0 - earlier.content_origin.0).abs() < 1.0
            && (previous.bounds.x - earlier.bounds.x).abs() < 1.0,
        "sampling restarts at the picture's x=400, drawn where the pane is: origin {:?} bounds {:?}",
        previous.content_origin,
        previous.bounds
    );
}

#[test]
fn a_sliding_pane_keeps_the_opening_card_on_the_ground_it_has_left() {
    // B slides from the right half toward the left while it shrinks. At one
    // fifth it still covers x=320..680, but the strip of ground it publishes
    // is clipped to that current rect, so the strip's left edge is 320 rather
    // than the destination edge at 200. The new window's slot starts at 200.
    // Classifying the strip by the clipped edge rejects it, and the card then
    // scales across B.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let after = [
        window(2, rect(0.0, 0.0, 200.0, 600.0)),
        window(3, rect(200.0, 0.0, 600.0, 600.0)),
    ];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let sample = morph.sample(frame_at(origin, 20), grid());
    let cover = sample
        .panes
        .iter()
        .filter(|pane| pane.window == live(2))
        .map(|pane| pane.bounds.x + pane.bounds.width)
        .fold(0.0, f32::max);
    let card = placed(&sample, 3);
    assert!(
        card.bounds.x + 1.0 >= cover && card.bounds.width > 1.0,
        "the card {:?} must stay to the right of the moving pane at {cover}",
        card.bounds
    );
}

#[test]
fn a_pane_sliding_the_other_way_keeps_the_opening_card_beside_it() {
    // The mirror. B's left edge retreats toward x=600 while B itself is still
    // at x=120. The new window on the left must stop at that moving edge.
    let origin = origin();
    let before = [window(2, rect(0.0, 0.0, 400.0, 600.0))];
    let after = [
        window(3, rect(0.0, 0.0, 600.0, 600.0)),
        window(2, rect(600.0, 0.0, 200.0, 600.0)),
    ];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let sample = morph.sample(frame_at(origin, 20), grid());
    let cover = sample
        .panes
        .iter()
        .filter(|pane| pane.window == live(2))
        .map(|pane| pane.bounds.x)
        .fold(f32::MAX, f32::min);
    let card = placed(&sample, 3);
    assert!(
        card.bounds.x + card.bounds.width <= cover + 1.0 && card.bounds.width > 1.0,
        "the card {:?} must stay to the left of the moving pane at {cover}",
        card.bounds
    );
}

#[test]
fn an_opening_card_with_no_seam_does_not_snap_full_size_when_retargeted() {
    // The new window's slot is ground the neighbour never gives up, so the
    // gap is the slot itself and the card is the centered pop-in. Measuring
    // that gap and finding it already equal to the destination used to drop
    // the card, which is a snap to full size while the neighbour is still
    // moving.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 800.0))];
    let after = [
        window(1, rect(0.0, 0.0, 800.0, 400.0)),
        window(2, rect(0.0, 0.0, 400.0, 400.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let card = placed(&morph.sample(frame_at(origin, 50), grid()), 2);
    assert!(
        (card.bounds.x - 50.0).abs() < 1.0
            && (card.bounds.y - 50.0).abs() < 1.0
            && (card.bounds.width - 300.0).abs() < 1.0
            && (card.bounds.height - 300.0).abs() < 1.0,
        "no seam, so the card is the centered pop-in, three quarters of its slot: {:?}",
        card.bounds
    );

    morph.retarget(
        &after,
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the shrinking window still has ground to cover");
    assert!(
        spliced.changes().any(|change| matches!(
            change,
            PaneChange::Entered { window, resume, .. }
                if window == live(2) && (resume - 0.5).abs() < 1e-3
        )),
        "a centered pop-in must stay entered across a retarget to the same slot"
    );
    let carried = placed(&spliced.sample(frame_at(origin, 50), grid()), 2);
    assert!(
        (carried.bounds.width - 300.0).abs() < 1.0
            && (carried.bounds.height - 300.0).abs() < 1.0
            && (carried.opacity - 0.5).abs() < 1e-3,
        "the card must not snap to the full 400×400 slot: {:?} {}",
        carried.bounds,
        carried.opacity
    );
}

#[test]
fn a_retarget_keeps_the_closing_card_at_the_scale_it_had_reached() {
    // Halfway, the deleted window is 300×450 centered on the rect it
    // occupied, half faded. Restarting the close at mix 0 draws that rect
    // at full size and full opacity. The source rect stays the original
    // picture; carrying the scaled card would sample the wrong pixels and
    // shrink a card that is already small.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let after = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let card = departing(&morph.sample(frame_at(origin, 50), grid()), 2);
    assert!(
        (card.bounds.x - 450.0).abs() < 1.0
            && (card.bounds.y - 75.0).abs() < 1.0
            && (card.bounds.width - 300.0).abs() < 1.0
            && (card.bounds.height - 450.0).abs() < 1.0
            && (card.opacity - 0.5).abs() < 1e-3,
        "halfway the close is 300×450 and half faded: {:?}",
        card.bounds
    );

    morph.retarget(
        &[window(1, rect(0.0, 0.0, 700.0, 600.0))],
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("the survivor is still growing toward a new width");
    let exited = spliced
        .changes()
        .find(|change| matches!(change, PaneChange::Exited { window, .. } if *window == live(2)))
        .expect("window 2 is still closing");
    assert!(
        matches!(
            exited,
            PaneChange::Exited { from, resume, .. }
                if (from.x - 400.0).abs() < 1e-3
                    && (from.width - 400.0).abs() < 1e-3
                    && (from.height - 600.0).abs() < 1e-3
                    && (resume - 0.5).abs() < 1e-3
        ),
        "the close keeps the original source rect and the mix it had reached: {exited:?}"
    );
    let carried = departing(&spliced.sample(frame_at(origin, 50), grid()), 2);
    assert!(
        (carried.bounds.x - card.bounds.x).abs() < 1.0
            && (carried.bounds.y - card.bounds.y).abs() < 1.0
            && (carried.bounds.width - card.bounds.width).abs() < 1.0
            && (carried.bounds.height - card.bounds.height).abs() < 1.0
            && (carried.opacity - card.opacity).abs() < 1e-3
            && carried.sample_size == Some((400.0, 600.0)),
        "the splice frame must keep the closing card {:?}, not restore it full size: {:?}",
        card.bounds,
        carried.bounds
    );
}

#[test]
fn a_sampled_projection_is_not_visible_to_a_hit_test_until_it_has_been_presented() {
    // Sampling places the panes for a frame that may never reach the screen:
    // the render pass can still lose the surface, or abandon the frame for
    // want of content, after this point. Publishing at sample time would leave
    // hit testing answering about pixels nobody saw, which is the one thing
    // the projection exists to prevent.
    let mut render = empty_render();
    render.compositor.pane_motion = linear_100ms();
    let origin = origin();
    install(
        &mut render,
        &[window(1, rect(0.0, 0.0, 800.0, 600.0))],
        origin,
    );
    install(
        &mut render,
        &[window(1, rect(400.0, 0.0, 400.0, 600.0))],
        origin,
    );

    let composition = render.sample_pane_layout(
        &crate::render_thread::render_pass::surface::SurfaceAcquired::for_test(),
        frame_at(origin, 50),
        grid(),
    );
    assert!(!composition.blits.is_empty(), "the panes are in motion");
    assert!(
        composition.projection.is_some(),
        "the sample computed one, it just has not been published"
    );
    assert!(
        render.compositor.interaction.is_none(),
        "nothing was presented, so no projection is in force"
    );

    render.publish_submitted_projection(composition.projection);
    assert!(
        render.compositor.interaction.is_some(),
        "presenting the frame is what puts its projection in force"
    );
}

// =======================================================================
// Entering and leaving
// =======================================================================

#[test]
fn a_leaving_pane_reads_the_previous_composition_because_the_new_one_has_none_of_it() {
    // Its window is absent from the destination presentation entirely. Reading
    // the composed picture at its old rect would blit whatever replaced it,
    // wearing the departing pane's geometry.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let after = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let leaving = departing(&morph.sample(frame_at(origin, 50), grid()), 2);
    assert_eq!(leaving.source, neomacs_renderer_wgpu::PaneSource::Previous);
    // Halfway, the deleted window is 75% of the rect it occupied, centered
    // there, and half faded. It samples that whole old rect.
    assert!(
        (leaving.bounds.x - 450.0).abs() < 1.0
            && (leaving.bounds.y - 75.0).abs() < 1.0
            && (leaving.bounds.width - 300.0).abs() < 1.0
            && (leaving.bounds.height - 450.0).abs() < 1.0,
        "pop-out was {:?}",
        leaving.bounds
    );
    assert!((leaving.opacity - 0.5).abs() < 1e-3);
    assert_eq!(leaving.content_origin, (400.0, 0.0));
    assert_eq!(leaving.sample_size, Some((400.0, 600.0)));
}

#[test]
fn a_mixed_morph_drives_resizing_and_moving_panes_on_one_shared_clock() {
    // Geometry is one curve for the whole morph: adjacent panes tile, so two
    // panes on two clocks would disagree about where their shared edge is.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    // Window 1 resizes; window 2 only moves.
    let after = [
        window(1, rect(0.0, 0.0, 300.0, 600.0)),
        window(2, rect(300.0, 0.0, 400.0, 600.0)),
    ];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    let mid = morph.sample(frame_at(origin, 50), grid());
    let w1 = placed(&mid, 1);
    let w2 = placed(&mid, 2);
    assert_eq!(
        w1.bounds.x + w1.bounds.width,
        w2.bounds.x,
        "shared edge must stay flush on the single clock"
    );

    let arrived = morph.sample(frame_at(origin, 100), grid());
    assert!(
        (arrived.motion.progress - 1.0).abs() < 1e-3 && arrived.motion.finished,
        "the shared clock must finish at 100ms: {:?}",
        arrived.motion
    );
}

#[test]
fn an_entering_pane_fades_in_and_the_morph_ends_with_the_boxes() {
    // Only the single layout clock runs. A new window scales up and fades in,
    // and the morph ends when the boxes land.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    let early_sample = morph.sample(frame_at(origin, 10), grid());
    let late_sample = morph.sample(frame_at(origin, 90), grid());
    let early = placed(&early_sample, 2);
    let late = placed(&late_sample, 2);
    assert!(
        (early.opacity - 0.1).abs() < 1e-3 && late.opacity > early.opacity,
        "the new window fades in: {} then {}",
        early.opacity,
        late.opacity
    );
    assert!(
        late.bounds.width > early.bounds.width && late.bounds.height > early.bounds.height,
        "the new window scales on both axes: {:?} then {:?}",
        early.bounds,
        late.bounds
    );

    let arrived = morph.sample(frame_at(origin, 100), grid());
    assert!(
        arrived.motion.finished,
        "the morph must finish when the boxes arrive"
    );
}

#[test]
fn a_close_at_full_size_is_marked_apart_from_the_survivors_old_picture() {
    // The first frame draws the deleted window at the rect it occupied, so
    // its sample matches that rect. The survivor's old wrapping matches its
    // rect too. Only the close is marked, which is what keeps it under the
    // survivor once their boxes cross.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let after = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let blits = morph.sample(frame_at(origin, 0), grid()).pane_blits();
    let previous: Vec<_> = blits
        .iter()
        .filter(|blit| blit.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .collect();
    assert!(
        previous
            .iter()
            .any(|blit| blit.closing && (blit.bounds.x - 400.0).abs() < 1.0),
        "the deleted window is a close even at full size: {previous:?}"
    );
    assert!(
        previous
            .iter()
            .any(|blit| !blit.closing && blit.bounds.x < 1.0),
        "the survivor's old picture is not a close: {previous:?}"
    );
}

#[test]
fn a_departing_pane_scales_down_and_fades() {
    // A deleted window shrinks toward the center of the rect it occupied
    // and fades out. The survivor's box grows underneath it.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let after = [window(1, rect(0.0, 0.0, 800.0, 600.0))];

    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let early_sample = morph.sample(frame_at(origin, 10), grid());
    let late_sample = morph.sample(frame_at(origin, 90), grid());
    let early = departing(&early_sample, 2);
    let late = departing(&late_sample, 2);
    assert!(
        early.opacity > late.opacity && (early.opacity - 0.9).abs() < 1e-3,
        "fades out: {} then {}",
        early.opacity,
        late.opacity
    );
    assert!(
        late.bounds.width < early.bounds.width && late.bounds.height < early.bounds.height,
        "scales down on both axes: {:?} then {:?}",
        early.bounds,
        late.bounds
    );
}

#[test]
fn deleting_a_window_leaves_the_old_picture_standing_where_the_survivor_has_not_reached() {
    // `C-x 0`: the left window shrinks toward the center of its old rect and
    // fades, while the right one grows across that ground. The two rectangles
    // cross. The pass paints the survivor after the closing card, so the
    // survivor's box covers the card and the close shows only in the ground
    // the survivor has not reached.
    let origin = origin();
    let before = [
        window(1, rect(0.0, 0.0, 656.0, 1200.0)),
        window(2, rect(656.0, 0.0, 656.0, 1200.0)),
    ];
    let after = [window(2, rect(0.0, 0.0, 1312.0, 1200.0))];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    let sample = morph.sample(frame_at(origin, 50), grid());
    // Halfway the deleted window is 75% of 656×1200, centered on that rect.
    let leaving = departing(&sample, 1);
    assert_eq!(leaving.source, neomacs_renderer_wgpu::PaneSource::Previous);
    assert!(
        (leaving.bounds.width - 492.0).abs() < 1.0 && (leaving.bounds.height - 900.0).abs() < 1.0,
        "the deleted window scaled to {:?}",
        leaving.bounds
    );
    assert!((leaving.opacity - 0.5).abs() < 1e-3, "faded to half");
    assert_eq!(leaving.content_origin, (0.0, 0.0));

    let survivor = placed(&sample, 2);
    assert!(
        (survivor.painted.x - 328.0).abs() < 1.0,
        "the survivor should be revealed from {}, not {:?}",
        328.0,
        survivor.painted
    );
}

#[test]
fn an_entering_pane_grows_and_a_leaving_one_shrinks() {
    // The new window scales up and fades in. The deleted window scales down
    // and fades out. The windows that stay keep opacity 1.
    let origin = origin();
    let split_before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let split_after = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let entering = PaneLayoutMorph::try_new(&split_before, &split_after, linear_100ms(), origin)
        .expect("a morph");
    let early_sample = entering.sample(frame_at(origin, 10), grid());
    let late_sample = entering.sample(frame_at(origin, 90), grid());
    let early = placed(&early_sample, 2);
    let late = placed(&late_sample, 2);
    assert!(early.opacity < late.opacity);
    assert!(late.bounds.width > early.bounds.width && late.bounds.height > early.bounds.height);

    let delete_after = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let leaving = PaneLayoutMorph::try_new(&split_after, &delete_after, linear_100ms(), origin)
        .expect("a morph");
    let early_sample = leaving.sample(frame_at(origin, 10), grid());
    let late_sample = leaving.sample(frame_at(origin, 90), grid());
    let early = departing(&early_sample, 2);
    let late = departing(&late_sample, 2);
    assert!(early.opacity > late.opacity, "fades out");
    assert!(
        late.bounds.width < early.bounds.width && late.bounds.height < early.bounds.height,
        "scales down: {:?} then {:?}",
        early.bounds,
        late.bounds
    );
}

#[test]
fn a_persisted_pane_stays_opaque_and_shows_its_old_picture_while_it_moves() {
    // The destination underlayer stays opaque so a click still resolves. The
    // picture on screen during the motion is the old one, also opaque, and
    // it covers the current rect rather than the settled one.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 400.0, 600.0))];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    for ms in [0, 50, 100] {
        let sample = morph.sample(frame_at(origin, ms), grid());
        let pane = placed(&sample, 1);
        assert!(sample.pane_blits().iter().all(|b| b.opacity == 1.0));
        assert_eq!(pane.source, neomacs_renderer_wgpu::PaneSource::Destination);
    }
    let mid_sample = morph.sample(frame_at(origin, 50), grid());
    let mid = all_placed(&mid_sample, 1);
    let cover = mid
        .iter()
        .find(|pane| pane.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .expect("the old picture is what is drawn");
    assert!(mid_sample.pane_blits().iter().all(|b| b.opacity == 1.0));
    assert!(
        (cover.bounds.width - 600.0).abs() < 1.0,
        "the old picture covers the current rect, not the settled 400: {:?}",
        cover.bounds
    );
}

// =======================================================================
// Reflow: a pane whose width changed
// =======================================================================

/// Every placement for `id`, in draw order.
fn all_placed(sample: &LayoutSample, id: i64) -> Vec<PanePlacement> {
    sample
        .panes
        .iter()
        .filter(|placement| placement.window == live(id))
        .copied()
        .collect()
}

#[test]
fn a_pane_whose_width_changed_shows_its_old_wrapping_while_it_is_still_the_old_shape() {
    // The destination picture holds the new line breaks. Drawing only that
    // would rewrap the text on the first frame while the box is still wide.
    // The old picture is clipped to the current rect, opaque, and the new
    // wrap snaps in when the motion ends. There is no crossfade.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 400.0, 600.0))];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");

    let sample = morph.sample(frame_at(origin, 50), grid());
    let placements = all_placed(&sample, 1);
    assert!(
        sample
            .pane_blits()
            .iter()
            .all(|blit| (blit.opacity - 1.0).abs() < 1e-6),
        "the old wrapping does not fade"
    );
    let previous: Vec<_> = placements
        .iter()
        .filter(|pane| pane.source == neomacs_renderer_wgpu::PaneSource::Previous)
        .collect();
    let destination: Vec<_> = placements
        .iter()
        .filter(|pane| pane.source == neomacs_renderer_wgpu::PaneSource::Destination)
        .collect();
    assert!(!previous.is_empty(), "the old wrapping is still on screen");
    assert_eq!(destination.len(), 1, "one destination underlayer");
    let left = previous
        .iter()
        .map(|pane| pane.bounds.x)
        .fold(f32::MAX, f32::min);
    let right = previous
        .iter()
        .map(|pane| pane.bounds.x + pane.bounds.width)
        .fold(0.0, f32::max);
    assert!((left - 0.0).abs() < 1e-3);
    assert!(
        (right - 600.0).abs() < 1.0,
        "the old picture covers the current 600px, not the settled 400: {right}"
    );
}

#[test]
fn a_pane_that_only_moved_does_not_crossfade_anything() {
    // Its text did not rewrap, so the destination picture is correct for it at
    // every instant. Crossfading would cost a texture and soften the glyphs for
    // the duration, to show two pictures that are the same.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 400.0, 600.0))];
    let after = [window(1, rect(400.0, 0.0, 400.0, 600.0))];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let sample = morph.sample(frame_at(origin, 50), grid());
    let placements = all_placed(&sample, 1);
    assert_eq!(placements.len(), 1);
    assert_eq!(
        placements[0].source,
        neomacs_renderer_wgpu::PaneSource::Destination
    );
    assert!(sample.pane_blits().iter().all(|b| b.opacity == 1.0));
}

#[test]
fn the_outgoing_wrapping_is_anchored_where_the_reader_last_saw_it() {
    // Anchoring it at the destination origin instead would slide the old text
    // sideways as it faded, so the reader would watch their lines move twice.
    let origin = origin();
    let before = [window(1, rect(100.0, 0.0, 700.0, 600.0))];
    let after = [window(1, rect(400.0, 0.0, 400.0, 600.0))];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    for ms in [0, 50, 100] {
        let ghost = all_placed(&morph.sample(frame_at(origin, ms), grid()), 1)[0];
        assert_eq!(
            ghost.content_origin,
            (100.0, 0.0),
            "the old picture is sampled where it was, at every instant"
        );
    }
}

#[test]
fn a_reflow_ghost_never_answers_a_hit_test() {
    // It shows the PREVIOUS presentation's wrapping, so a point inside it does
    // not name a position in the destination at all. Including it would let a
    // click resolve against text on its way off screen.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(0.0, 0.0, 400.0, 600.0))];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let sample = morph.sample(frame_at(origin, 50), grid());
    let projection = sample.projection(neomacs_display_protocol::PresentationId::new(3));
    assert_eq!(
        projection.panes().len(),
        1,
        "one pane, one transform — the ghost is not a place you can click"
    );
}

#[test]
fn a_pane_moving_under_a_still_pointer_changes_what_the_pointer_is_over() {
    // The reason hover has to be re-resolved per frame while panes move.
    // Hover is otherwise computed when a pointer event arrives; if the user
    // holds still during a `split-window`, no event fires, and the shader
    // keeps the u/v of a pane position that has since travelled. The
    // projection is what makes that observable: the same surface point maps
    // to a different content position at each instant of the motion.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let after = [window(1, rect(400.0, 0.0, 400.0, 600.0))];
    let morph = PaneLayoutMorph::try_new(&before, &after, linear_100ms(), origin).expect("a morph");
    let presentation = neomacs_display_protocol::PresentationId::new(5);
    let still = neomacs_display_protocol::GeometryPoint::<
        neomacs_display_protocol::RootSurfaceSpace,
        neomacs_display_protocol::LogicalPixels,
    >::from_px(500.0, 10.0)
    .expect("a finite point");

    let early = morph
        .sample(frame_at(origin, 25), grid())
        .projection(presentation)
        .map(still)
        .expect("mapped")
        .x();
    let late = morph
        .sample(frame_at(origin, 75), grid())
        .projection(presentation)
        .map(still)
        .expect("mapped")
        .x();
    assert!(
        (early - late).abs() > 1.0,
        "an unmoved pointer is over different content as the pane travels \
         ({early} then {late}); resolving hover only on pointer events would \
         report the first answer for the whole motion"
    );
}

#[test]
fn cut_axis_keeps_trailing_chrome_when_squeezed_below_combined_chrome() {
    // Header line (20px) + mode line (20px) = 40px, squeezed into 30px.
    // Trailing chrome (mode line) must win the squeeze, matching GNU Emacs.
    let spans = cut_axis(0.0, 200.0, 0.0, 30.0, 20.0, 20.0);
    assert_eq!(
        spans,
        vec![
            Span {
                dest: 0.0,
                source: 0.0,
                extent: 10.0,
            },
            Span {
                dest: 10.0,
                source: 180.0,
                extent: 20.0,
            },
        ],
        "trailing chrome must keep its full 20px while leading chrome yields to 10px"
    );

    // Squeezed tighter than trailing chrome alone: only the trailing chrome remains.
    let tight = cut_axis(0.0, 200.0, 0.0, 15.0, 20.0, 20.0);
    assert_eq!(
        tight,
        vec![Span {
            dest: 0.0,
            source: 185.0,
            extent: 15.0,
        }]
    );
}

#[test]
fn retarget_preserves_chrome_insets_for_newly_entered_pane() {
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let split = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let mut morph =
        PaneLayoutMorph::try_new(&before, &split, linear_100ms(), origin).expect("a morph");

    // Mid-flight, split window 2 vertically so window 3 enters with a 20px mode line.
    let mut w3 = window(3, rect(400.0, 300.0, 400.0, 300.0));
    w3.geometry = neomacs_display_protocol::PresentedWindowGeometry::Complete {
        cell_origin: neomacs_display_protocol::PresentedCellOrigin::default(),
        regions: neomacs_display_protocol::PresentedWindowRegions {
            outer: rect(400.0, 300.0, 400.0, 300.0),
            text_body: rect(400.0, 300.0, 400.0, 280.0),
            ..neomacs_display_protocol::PresentedWindowRegions::default()
        },
    };
    let retargeted = [
        window(1, rect(0.0, 0.0, 400.0, 600.0)),
        window(2, rect(400.0, 0.0, 400.0, 300.0)),
        w3,
    ];
    morph.retarget(
        &retargeted,
        linear_100ms(),
        origin.plus(Duration::from_millis(50)),
    );
    let spliced = morph
        .spliced(frame_at(origin, 50))
        .expect("retarget must produce a spliced morph");

    let entered_insets = spliced
        .changes()
        .find_map(|change| match change {
            PaneChange::Entered { window, insets, .. } if window == live(3) => Some(insets),
            _ => None,
        })
        .expect("window 3 must be Entered in the spliced morph");
    assert_eq!(
        entered_insets,
        ChromeInsets::for_test(0.0, 20.0, 0.0, 0.0),
        "retargeting must preserve the entering window's chrome insets"
    );
}

#[test]
fn entering_pane_on_the_leading_side_meets_the_moving_edge() {
    // `(split-window nil nil 'left)` and `'above` use the same pop-in as
    // `C-x 2` and `C-x 3`: both axes, inside the ground the window that
    // stays has given up, flush with the edge that window is moving.
    let origin = origin();
    let before = [window(1, rect(0.0, 0.0, 800.0, 600.0))];
    let split_left = [
        window(2, rect(0.0, 0.0, 400.0, 600.0)),
        window(1, rect(400.0, 0.0, 400.0, 600.0)),
    ];
    let left_morph =
        PaneLayoutMorph::try_new(&before, &split_left, linear_100ms(), origin).expect("a morph");

    let start = left_morph.sample(frame_at(origin, 0), grid());
    assert!(
        start.panes.iter().all(|pane| pane.window != live(2)),
        "at t=0 the pop-in has not faded in"
    );

    let mid = left_morph.sample(frame_at(origin, 50), grid());
    let entering_left = placed(&mid, 2);
    let shrinking_right = placed(&mid, 1);
    assert!(
        (entering_left.bounds.x - 0.0).abs() < 1.0
            && (entering_left.bounds.y - 150.0).abs() < 1.0
            && (entering_left.bounds.width - 200.0).abs() < 1.0
            && (entering_left.bounds.height - 300.0).abs() < 1.0,
        "left split stays inside the gap: {:?}",
        entering_left.bounds
    );
    assert!(
        (shrinking_right.bounds.x - 200.0).abs() < 1.0
            && (entering_left.bounds.x + entering_left.bounds.width - shrinking_right.bounds.x)
                .abs()
                < 1e-3,
        "the new window covers the one that is moving: {:?} against {:?}",
        entering_left.bounds,
        shrinking_right.bounds
    );

    // `(split-window nil nil 'above)`.
    let split_above = [
        window(2, rect(0.0, 0.0, 800.0, 300.0)),
        window(1, rect(0.0, 300.0, 800.0, 300.0)),
    ];
    let above_morph =
        PaneLayoutMorph::try_new(&before, &split_above, linear_100ms(), origin).expect("a morph");

    let start = above_morph.sample(frame_at(origin, 0), grid());
    assert!(
        start.panes.iter().all(|pane| pane.window != live(2)),
        "at t=0 the pop-in has not faded in"
    );

    let mid = above_morph.sample(frame_at(origin, 50), grid());
    let entering_above = placed(&mid, 2);
    let shrinking_below = placed(&mid, 1);
    assert!(
        (entering_above.bounds.x - 200.0).abs() < 1.0
            && (entering_above.bounds.y - 0.0).abs() < 1.0
            && (entering_above.bounds.width - 400.0).abs() < 1.0
            && (entering_above.bounds.height - 150.0).abs() < 1.0,
        "above split stays inside the gap: {:?}",
        entering_above.bounds
    );
    assert!(
        (shrinking_below.bounds.y - 150.0).abs() < 1.0
            && (entering_above.bounds.y + entering_above.bounds.height - shrinking_below.bounds.y)
                .abs()
                < 1e-3,
        "the new window covers the one that is moving: {:?} against {:?}",
        entering_above.bounds,
        shrinking_below.bounds
    );
}
