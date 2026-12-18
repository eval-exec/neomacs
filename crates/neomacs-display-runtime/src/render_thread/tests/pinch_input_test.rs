use super::{CONTINUATION_DX, MIN_PINCH_SCALE, PinchInput, PinchOutput};
use winit::event::TouchPhase;

#[test]
fn started_moved_ended_tracks_cumulative_scale_like_gnu_nsterm() {
    let mut pinch = PinchInput::default();

    assert_eq!(
        pinch.convert(0.05, TouchPhase::Started),
        Some(PinchOutput {
            dx: 0.0,
            dy: 0.0,
            scale: 1.05,
            angle: 0.0,
        })
    );
    assert_eq!(
        pinch.convert(0.10, TouchPhase::Moved),
        Some(PinchOutput {
            dx: CONTINUATION_DX,
            dy: 0.0,
            scale: 1.1500000000000001,
            angle: 0.0,
        })
    );
    assert_eq!(
        pinch.convert(0.0, TouchPhase::Ended),
        Some(PinchOutput {
            dx: CONTINUATION_DX,
            dy: 0.0,
            scale: 1.1500000000000001,
            angle: 0.0,
        })
    );
    // Spurious Ended after gesture completion is ignored.
    assert_eq!(pinch.convert(0.0, TouchPhase::Ended), None);

    // Next gesture starts fresh from 1.0 + delta with dx = 0.0.
    assert_eq!(
        pinch.convert(-0.10, TouchPhase::Started),
        Some(PinchOutput {
            dx: 0.0,
            dy: 0.0,
            scale: 0.9,
            angle: 0.0,
        })
    );
}

#[test]
fn cancelled_ends_gesture_and_resets_state() {
    let mut pinch = PinchInput::default();
    let _ = pinch.convert(0.2, TouchPhase::Started);
    let end = pinch
        .convert(-0.05, TouchPhase::Cancelled)
        .expect("cancelled emits final continuation");
    assert_eq!(end.dx, CONTINUATION_DX);
    assert!((end.scale - 1.15).abs() < 1e-12);
    assert_eq!(pinch.convert(0.0, TouchPhase::Cancelled), None);
}

#[test]
fn non_positive_scale_is_clamped_to_positive_floor() {
    let mut pinch = PinchInput::default();
    let start = pinch
        .convert(-1.5, TouchPhase::Started)
        .expect("started clamps");
    assert_eq!(start.dx, 0.0);
    assert_eq!(start.scale, MIN_PINCH_SCALE);

    let moved = pinch
        .convert(-0.5, TouchPhase::Moved)
        .expect("moved stays clamped");
    assert_eq!(moved.dx, CONTINUATION_DX);
    assert_eq!(moved.scale, MIN_PINCH_SCALE);

    // Reversing direction immediately increases scale from the floor.
    let reversed = pinch
        .convert(0.25, TouchPhase::Moved)
        .expect("reversing pinch increases from floor");
    assert!((reversed.scale - (MIN_PINCH_SCALE + 0.25)).abs() < 1e-12);
}

#[test]
fn non_finite_deltas_are_dropped_without_poisoning_state() {
    let mut pinch = PinchInput::default();
    let _ = pinch.convert(0.2, TouchPhase::Started);
    assert_eq!(pinch.convert(f64::NAN, TouchPhase::Moved), None);
    assert_eq!(pinch.convert(f64::INFINITY, TouchPhase::Moved), None);
    assert_eq!(pinch.convert(f64::NEG_INFINITY, TouchPhase::Moved), None);

    let next = pinch
        .convert(0.1, TouchPhase::Moved)
        .expect("valid delta after non-finite delta still accumulates");
    assert!((next.scale - 1.3).abs() < 1e-12);
}

#[test]
fn moved_without_started_initializes_sequence_with_zero_dx() {
    let mut pinch = PinchInput::default();
    let first = pinch
        .convert(0.1, TouchPhase::Moved)
        .expect("moved without started begins sequence");
    assert_eq!(first.dx, 0.0);
    assert!((first.scale - 1.1).abs() < 1e-12);

    let second = pinch
        .convert(0.1, TouchPhase::Moved)
        .expect("subsequent moved continues sequence");
    assert_eq!(second.dx, CONTINUATION_DX);
    assert!((second.scale - 1.2).abs() < 1e-12);
}

#[test]
fn reset_clears_active_gesture() {
    let mut pinch = PinchInput::default();
    let _ = pinch.convert(0.3, TouchPhase::Started);
    pinch.reset();
    assert_eq!(pinch.convert(0.0, TouchPhase::Ended), None);
}
