use super::*;
use winit::dpi::PhysicalPosition;

fn target() -> ScrollTarget {
    ScrollTarget {
        frame: 1,
        window: Some(DisplayWindowId::new(2)),
        buffer: Some(3),
        height: 64.0,
        scale: 2.0,
        policy: ScrollInputPolicy::generic(),
        modifiers: 0,
        device: Some(DeviceId::from_raw(4)),
    }
}

#[test]
fn native_pixels_are_scaled_once_and_tiny_motion_is_conserved() {
    let mut input = ScrollInput::default();
    let mut sum = 0.0;
    for _ in 0..80 {
        if let ScrollOutcome::Emit(ScrollDelta::Pixels { x, y }) = input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.25)),
            target(),
            TouchPhase::Moved,
            ScrollSource::Finger,
        ) {
            assert_eq!(x, 0.0);
            assert!(y >= 1.0);
            sum += y;
        }
    }
    assert_eq!(sum, 10.0);
}

#[test]
fn xi2_units_use_logical_viewport_and_only_x11_factor() {
    let mut input = ScrollInput::default();
    let mut t = target();
    t.policy = ScrollInputPolicy::x11(0.5);
    assert_eq!(
        input.convert(
            MouseScrollDelta::ContinuousLineDelta(0.125, -2.0),
            t,
            TouchPhase::Moved,
            ScrollSource::Wheel,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: 1.0, y: -16.0 })
    );
    // A native pixel distance is independent of the X11 wheel-distance policy.
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(2.0, -4.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: 1.0, y: -2.0 })
    );
}

#[test]
fn wheel_fractions_preserve_detents_and_horizontal_magnitude() {
    let mut input = ScrollInput::default();
    for _ in 0..3 {
        assert_eq!(
            input.convert(
                MouseScrollDelta::LineDelta(0.25, 0.0),
                target(),
                TouchPhase::Moved,
                ScrollSource::Wheel,
            ),
            ScrollOutcome::Buffered
        );
    }
    assert_eq!(
        input.convert(
            MouseScrollDelta::LineDelta(0.25, 0.0),
            target(),
            TouchPhase::Moved,
            ScrollSource::Wheel,
        ),
        ScrollOutcome::Emit(ScrollDelta::Lines {
            x: 1.0,
            y: 0.0,
            travel: None
        })
    );
    assert_eq!(
        input.convert(
            MouseScrollDelta::LineDelta(-3.0, 0.0),
            target(),
            TouchPhase::Moved,
            ScrollSource::Wheel,
        ),
        ScrollOutcome::Emit(ScrollDelta::Lines {
            x: -3.0,
            y: 0.0,
            travel: None
        })
    );
}

#[test]
fn fractional_debt_cannot_leak_across_input_targets() {
    let original = target();
    let mut changed = Vec::new();
    let mut t = original;
    t.frame += 1;
    changed.push(t);
    let mut t = original;
    t.window = Some(DisplayWindowId::new(9));
    changed.push(t);
    let mut t = original;
    t.buffer = Some(9);
    changed.push(t);
    let mut t = original;
    t.device = Some(DeviceId::from_raw(9));
    changed.push(t);
    let mut t = original;
    t.modifiers = 1;
    changed.push(t);
    let mut t = original;
    t.scale = 3.0;
    changed.push(t);
    let mut t = original;
    t.height = 100.0;
    changed.push(t);
    let mut t = original;
    t.policy = ScrollInputPolicy::ns(0.5, true);
    changed.push(t);
    for new_target in changed {
        let mut input = ScrollInput::default();
        let delta = MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.4));
        assert_eq!(
            input.convert(delta, original, TouchPhase::Moved, ScrollSource::Finger),
            ScrollOutcome::Buffered
        );
        assert_eq!(
            input.convert(delta, original, TouchPhase::Moved, ScrollSource::Finger),
            ScrollOutcome::Buffered
        );
        assert_eq!(
            input.convert(delta, new_target, TouchPhase::Moved, ScrollSource::Finger),
            ScrollOutcome::Buffered
        );
    }
}

#[test]
fn gesture_end_and_invalid_input_discard_fractional_debt() {
    for end in [TouchPhase::Ended, TouchPhase::Cancelled] {
        let mut input = ScrollInput::default();
        let delta = MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.4));
        assert_eq!(
            input.convert(delta, target(), TouchPhase::Moved, ScrollSource::Finger),
            ScrollOutcome::Buffered
        );
        assert_eq!(
            input.convert(delta, target(), end, ScrollSource::Finger),
            ScrollOutcome::Buffered
        );
        assert_eq!(
            input.convert(delta, target(), TouchPhase::Moved, ScrollSource::Finger),
            ScrollOutcome::Buffered
        );
    }
    let mut input = ScrollInput::default();
    assert_eq!(
        input.convert(
            MouseScrollDelta::ContinuousLineDelta(0.0, f32::NAN),
            target(),
            TouchPhase::Moved,
            ScrollSource::Wheel,
        ),
        ScrollOutcome::Suppress
    );
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(f64::INFINITY, 0.0)),
            target(),
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Suppress
    );
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 2.0)),
            target(),
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: 0.0, y: 1.0 })
    );
}

#[test]
fn pixel_reversals_conserve_net_displacement() {
    let mut input = ScrollInput::default();
    let mut actual = 0.0;
    for y in [0.25, 0.25, 0.25, -0.25, -0.25, -0.25, 2.0, -2.0] {
        if let ScrollOutcome::Emit(ScrollDelta::Pixels { y, .. }) = input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, y)),
            target(),
            TouchPhase::Moved,
            ScrollSource::Finger,
        ) {
            actual += y;
        }
    }
    assert_eq!(actual, 0.0);
}

#[test]
fn ns_factor_scales_only_pixel_deltas_and_preserves_fractional_conservation() {
    let mut input = ScrollInput::default();
    let mut t = target();

    // Custom scaling: 0.5 and 2.0 on PixelDelta (scale = 2.0) on NS policy.
    t.policy = ScrollInputPolicy::ns(0.5, true);
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(4.0, -8.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: 1.0, y: -2.0 })
    );

    t.policy = ScrollInputPolicy::ns(2.0, true);
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(2.0, -4.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: 2.0, y: -4.0 })
    );

    // Zero factor suppresses pixel scrolling for Lisp while remaining a valid
    // buffered sample for raw consumers.
    t.policy = ScrollInputPolicy::ns(0.0, true);
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(4.0, -8.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Buffered
    );

    // Negative factor reverses direction per GNU nsterm.m:7911-7915.
    t.policy = ScrollInputPolicy::ns(-0.5, true);
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(4.0, -8.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: -1.0, y: 2.0 })
    );

    // Non-finite factor resets and drops rather than producing NaN/Inf.
    t.policy = ScrollInputPolicy::ns(f64::NAN, true);
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(4.0, -8.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Suppress
    );

    // LineDelta and ContinuousLineDelta are unaffected by ns_factor.
    t.policy = ScrollInputPolicy::ns(0.5, true);
    assert_eq!(
        input.convert(
            MouseScrollDelta::LineDelta(0.0, -2.0),
            t,
            TouchPhase::Moved,
            ScrollSource::Wheel,
        ),
        ScrollOutcome::Emit(ScrollDelta::Lines {
            x: 0.0,
            y: -2.0,
            travel: Some(WheelTravel {
                columns: 0.0,
                lines: -2.0
            })
        })
    );
    assert_eq!(
        input.convert(
            MouseScrollDelta::ContinuousLineDelta(0.0, -1.0),
            t,
            TouchPhase::Moved,
            ScrollSource::Wheel,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: 0.0, y: -16.0 })
    );

    // Fractional conservation still holds under ns_factor = 0.5.
    let mut sum = 0.0;
    for _ in 0..80 {
        if let ScrollOutcome::Emit(ScrollDelta::Pixels { y, .. }) = input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.5)),
            t,
            TouchPhase::Moved,
            ScrollSource::Finger,
        ) {
            sum += y;
        }
    }
    assert_eq!(sum, 10.0);
}

#[test]
fn ns_suppressed_momentum_emits_touch_end_once_per_momentum_sequence_like_gnu_nsterm() {
    let mut input = ScrollInput::default();
    let mut t = target();
    t.policy = ScrollInputPolicy::ns(1.0, false);

    // Active finger scroll resets momentum phase to Idle.
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: 0.0, y: -2.0 })
    );

    // First momentum sample after finger lift emits ONE TouchEnd (nsterm.m:7803-7813).
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Momentum,
        ),
        ScrollOutcome::TouchEnd
    );

    // Subsequent momentum samples in the same coast are suppressed (nsterm.m:7819-7821).
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Momentum,
        ),
        ScrollOutcome::Suppress
    );

    // A new finger event re-arms the momentum transition so the next coast
    // emits TouchEnd again.
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Finger,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: 0.0, y: -2.0 })
    );
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Momentum,
        ),
        ScrollOutcome::TouchEnd
    );

    // Non-NS surfaces never suppress momentum or emit NS touch-end.
    t.policy = ScrollInputPolicy::generic();
    assert_eq!(
        input.convert(
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
            t,
            TouchPhase::Moved,
            ScrollSource::Momentum,
        ),
        ScrollOutcome::Emit(ScrollDelta::Pixels { x: 0.0, y: -2.0 })
    );
}

#[test]
fn subpixel_samples_buffer_while_suppressed_ns_momentum_emits_touch_end_then_suppress() {
    let mut input = ScrollInput::default();
    let mut t = target();
    t.policy = ScrollInputPolicy::ns(1.0, false);

    // Valid subpixel sample `(0.25, -0.5)` at scale 2.0 rounds to zero for Lisp
    // and is retained in fractional debt.
    let subpixel = input.convert(
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.25, -0.5)),
        t,
        TouchPhase::Moved,
        ScrollSource::Finger,
    );
    assert_eq!(subpixel, ScrollOutcome::Buffered);

    // Suppressed NS momentum emits TouchEnd once, then Suppress.
    let first_momentum = input.convert(
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
        t,
        TouchPhase::Moved,
        ScrollSource::Momentum,
    );
    assert_eq!(first_momentum, ScrollOutcome::TouchEnd);

    let next_momentum = input.convert(
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -4.0)),
        t,
        TouchPhase::Moved,
        ScrollSource::Momentum,
    );
    assert_eq!(next_momentum, ScrollOutcome::Suppress);
}

/// GNU `src/nsterm.m:7879-7897`: every click of a mouse wheel scrolls, even
/// one that macOS reports as a tenth of a line, and nothing is carried over.
#[test]
fn ns_wheel_clicks_scroll_whole_lines_like_gnu_nsterm() {
    let mut input = ScrollInput::default();
    let mut lines = |acceleration: bool, x: f32, y: f32| {
        let mut target = target();
        target.policy = ScrollInputPolicy::ns(1.0, true).with_ns_acceleration(acceleration);
        input.convert(
            MouseScrollDelta::LineDelta(x, y),
            target,
            TouchPhase::Moved,
            ScrollSource::Wheel,
        )
    };
    let emit = |x: f32, y: f32| Some((x, y));
    for (x, y, accelerated, plain) in [
        (0.0, 0.1, emit(0.0, 1.0), emit(0.0, 1.0)),
        (0.0, 0.1, emit(0.0, 1.0), emit(0.0, 1.0)),
        (0.0, -0.1, emit(0.0, -1.0), emit(0.0, -1.0)),
        (0.0, 3.4, emit(0.0, 4.0), emit(0.0, 1.0)),
        (0.0, -7.0, emit(0.0, -7.0), emit(0.0, -1.0)),
        (-2.5, 0.0, emit(-3.0, 0.0), emit(-1.0, 0.0)),
        // The vertical axis wins unless it is zero.
        (5.0, 1.0, emit(0.0, 1.0), emit(0.0, 1.0)),
        (0.0, 0.0, None, None),
    ] {
        // Both axes keep the distance the platform reported.
        let travel = Some(WheelTravel {
            columns: f64::from(x),
            lines: f64::from(y),
        });
        let outcome = |lines: Option<(f32, f32)>| {
            lines.map_or(ScrollOutcome::Buffered, |(x, y)| {
                ScrollOutcome::Emit(ScrollDelta::Lines { x, y, travel })
            })
        };
        assert_eq!(
            lines(true, x, y),
            outcome(accelerated),
            "accelerated ({x}, {y})"
        );
        assert_eq!(lines(false, x, y), outcome(plain), "plain ({x}, {y})");
    }
}
