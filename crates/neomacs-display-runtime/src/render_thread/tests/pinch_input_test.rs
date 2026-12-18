use super::{CONTINUATION_DX, MIN_PINCH_SCALE, PinchInput, PinchOutput};
use winit::event::{DeviceId, TouchPhase};

#[test]
fn started_moved_ended_tracks_cumulative_scale_like_gnu_nsterm() {
    let mut pinch = PinchInput::default();

    assert_eq!(
        pinch.convert(None, 0.05, TouchPhase::Started),
        Some(PinchOutput {
            dx: 0.0,
            dy: 0.0,
            scale: 1.05,
            angle: 0.0,
        })
    );
    assert_eq!(
        pinch.convert(None, 0.10, TouchPhase::Moved),
        Some(PinchOutput {
            dx: CONTINUATION_DX,
            dy: 0.0,
            scale: 1.1500000000000001,
            angle: 0.0,
        })
    );
    assert_eq!(
        pinch.convert(None, 0.0, TouchPhase::Ended),
        Some(PinchOutput {
            dx: CONTINUATION_DX,
            dy: 0.0,
            scale: 1.1500000000000001,
            angle: 0.0,
        })
    );
    // Spurious Ended after gesture completion is ignored.
    assert_eq!(pinch.convert(None, 0.0, TouchPhase::Ended), None);

    // Next gesture starts fresh from 1.0 + delta with dx = 0.0.
    assert_eq!(
        pinch.convert(None, -0.10, TouchPhase::Started),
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
    let _ = pinch.convert(None, 0.2, TouchPhase::Started);
    let end = pinch
        .convert(None, -0.05, TouchPhase::Cancelled)
        .expect("cancelled emits final continuation");
    assert_eq!(end.dx, CONTINUATION_DX);
    assert!((end.scale - 1.15).abs() < 1e-12);
    assert_eq!(pinch.convert(None, 0.0, TouchPhase::Cancelled), None);
}

#[test]
fn non_positive_scale_is_clamped_to_positive_floor() {
    let mut pinch = PinchInput::default();
    let start = pinch
        .convert(None, -1.5, TouchPhase::Started)
        .expect("started clamps");
    assert_eq!(start.dx, 0.0);
    assert_eq!(start.scale, MIN_PINCH_SCALE);

    let moved = pinch
        .convert(None, -0.5, TouchPhase::Moved)
        .expect("moved stays clamped");
    assert_eq!(moved.dx, CONTINUATION_DX);
    assert_eq!(moved.scale, MIN_PINCH_SCALE);

    // Reversing direction immediately increases scale from the floor.
    let reversed = pinch
        .convert(None, 0.25, TouchPhase::Moved)
        .expect("reversing pinch increases from floor");
    assert!((reversed.scale - (MIN_PINCH_SCALE + 0.25)).abs() < 1e-12);
}

#[test]
fn non_finite_deltas_are_dropped_without_poisoning_state() {
    let mut pinch = PinchInput::default();
    let _ = pinch.convert(None, 0.2, TouchPhase::Started);
    assert_eq!(pinch.convert(None, f64::NAN, TouchPhase::Moved), None);
    assert_eq!(pinch.convert(None, f64::INFINITY, TouchPhase::Moved), None);
    assert_eq!(
        pinch.convert(None, f64::NEG_INFINITY, TouchPhase::Moved),
        None
    );

    let next = pinch
        .convert(None, 0.1, TouchPhase::Moved)
        .expect("valid delta after non-finite delta still accumulates");
    assert!((next.scale - 1.3).abs() < 1e-12);
}

#[test]
fn moved_without_started_initializes_sequence_with_zero_dx() {
    let mut pinch = PinchInput::default();
    let first = pinch
        .convert(None, 0.1, TouchPhase::Moved)
        .expect("moved without started begins sequence");
    assert_eq!(first.dx, 0.0);
    assert!((first.scale - 1.1).abs() < 1e-12);

    let second = pinch
        .convert(None, 0.1, TouchPhase::Moved)
        .expect("subsequent moved continues sequence");
    assert_eq!(second.dx, CONTINUATION_DX);
    assert!((second.scale - 1.2).abs() < 1e-12);
}

#[test]
fn reset_clears_active_gesture() {
    let mut pinch = PinchInput::default();
    let _ = pinch.convert(None, 0.3, TouchPhase::Started);
    pinch.reset();
    assert_eq!(pinch.convert(None, 0.0, TouchPhase::Ended), None);
}

#[test]
fn per_device_pinch_gestures_are_isolated() {
    let mut pinch = PinchInput::default();
    let dev_a = Some(DeviceId::from_raw(1));
    let dev_b = Some(DeviceId::from_raw(2));

    let a_start = pinch
        .convert(dev_a, 0.10, TouchPhase::Started)
        .expect("device A starts");
    assert_eq!(a_start.dx, 0.0);
    assert!((a_start.scale - 1.10).abs() < 1e-12);

    // Second device starts its own gesture without corrupting device A.
    let b_start = pinch
        .convert(dev_b, -0.20, TouchPhase::Started)
        .expect("device B starts");
    assert_eq!(b_start.dx, 0.0);
    assert!((b_start.scale - 0.80).abs() < 1e-12);

    let a_moved = pinch
        .convert(dev_a, 0.05, TouchPhase::Moved)
        .expect("device A continues independently");
    assert_eq!(a_moved.dx, CONTINUATION_DX);
    assert!((a_moved.scale - 1.15).abs() < 1e-12);

    // Ending device A leaves device B active.
    let a_end = pinch
        .convert(dev_a, 0.0, TouchPhase::Ended)
        .expect("device A ends");
    assert_eq!(a_end.dx, CONTINUATION_DX);
    assert!((a_end.scale - 1.15).abs() < 1e-12);
    assert_eq!(pinch.convert(dev_a, 0.0, TouchPhase::Ended), None);

    let b_moved = pinch
        .convert(dev_b, 0.30, TouchPhase::Moved)
        .expect("device B continues after device A ended");
    assert_eq!(b_moved.dx, CONTINUATION_DX);
    assert!((b_moved.scale - 1.10).abs() < 1e-12);

    // Resetting only device B leaves an anonymous (None) gesture intact.
    let anon_start = pinch
        .convert(None, 0.40, TouchPhase::Started)
        .expect("anonymous device starts");
    assert_eq!(anon_start.dx, 0.0);
    pinch.reset_device(dev_b);
    assert_eq!(pinch.convert(dev_b, 0.0, TouchPhase::Ended), None);
    let anon_end = pinch
        .convert(None, 0.10, TouchPhase::Ended)
        .expect("anonymous device unaffected by reset_device(dev_b)");
    assert_eq!(anon_end.dx, CONTINUATION_DX);
    assert!((anon_end.scale - 1.50).abs() < 1e-12);
}

#[test]
fn extreme_finite_deltas_clamp_without_overflow_lockup() {
    let mut pinch = PinchInput::default();
    let start = pinch
        .convert(None, f64::MAX, TouchPhase::Started)
        .expect("started with f64::MAX");
    assert!(start.scale.is_finite());
    assert_eq!(start.scale, f64::MAX);

    let overflowed = pinch
        .convert(None, f64::MAX, TouchPhase::Moved)
        .expect("overflowing sum clamps to finite f64::MAX");
    assert!(overflowed.scale.is_finite());
    assert_eq!(overflowed.scale, f64::MAX);
    assert_eq!(overflowed.dx, CONTINUATION_DX);

    // Subsequent negative delta recovers from the upper clamp instead of
    // staying stuck at infinity.
    let recovered = pinch
        .convert(None, -f64::MAX, TouchPhase::Moved)
        .expect("negative delta recovers from upper clamp");
    assert!(recovered.scale.is_finite());
    assert_eq!(recovered.scale, MIN_PINCH_SCALE);

    let resumed = pinch
        .convert(None, 0.5, TouchPhase::Moved)
        .expect("gesture continues accumulating normally");
    assert!((resumed.scale - (MIN_PINCH_SCALE + 0.5)).abs() < 1e-12);
}

#[test]
fn non_finite_terminal_phase_clears_device_state() {
    let mut pinch = PinchInput::default();
    let dev = Some(DeviceId::from_raw(7));

    let start = pinch
        .convert(dev, 0.35, TouchPhase::Started)
        .expect("started");
    assert!((start.scale - 1.35).abs() < 1e-12);

    // Non-finite Ended drops output AND clears device state.
    assert_eq!(pinch.convert(dev, f64::NAN, TouchPhase::Ended), None);
    let next = pinch
        .convert(dev, 0.10, TouchPhase::Moved)
        .expect("moved after non-finite Ended starts fresh");
    assert_eq!(next.dx, 0.0);
    assert!((next.scale - 1.10).abs() < 1e-12);

    // Non-finite Cancelled also clears device state.
    assert_eq!(
        pinch.convert(dev, f64::INFINITY, TouchPhase::Cancelled),
        None
    );
    let after_cancel = pinch
        .convert(dev, 0.05, TouchPhase::Moved)
        .expect("moved after non-finite Cancelled starts fresh");
    assert_eq!(after_cancel.dx, 0.0);
    assert!((after_cancel.scale - 1.05).abs() < 1e-12);
}

#[test]
fn undelivered_start_preserves_accumulated_scale_and_start_marker() {
    let mut pinch = PinchInput::default();
    let dev = Some(DeviceId::from_raw(9));

    let start = pinch
        .convert(dev, 0.10, TouchPhase::Started)
        .expect("started");
    assert_eq!(start.dx, 0.0);
    assert!((start.scale - 1.10).abs() < 1e-12);

    // Simulate transient target lookup failure on Started.
    pinch.mark_start_undelivered(dev);

    // Next Moved accumulates delta AND still emits dx = 0.0 start marker.
    let first_delivered = pinch
        .convert(dev, 0.25, TouchPhase::Moved)
        .expect("first delivered moved");
    assert_eq!(first_delivered.dx, 0.0);
    assert!((first_delivered.scale - 1.35).abs() < 1e-12);

    // Subsequent Moved continues normally with CONTINUATION_DX.
    let second = pinch
        .convert(dev, 0.05, TouchPhase::Moved)
        .expect("second moved");
    assert_eq!(second.dx, CONTINUATION_DX);
    assert!((second.scale - 1.40).abs() < 1e-12);
}
