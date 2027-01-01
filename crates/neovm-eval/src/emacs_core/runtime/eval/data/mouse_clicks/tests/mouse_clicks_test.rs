use super::*;
use neomacs_display_protocol::frame_time::observe_platform_now;
use std::time::Duration;

const FUZZ: ClickFuzz = ClickFuzz::new(3);
const LIMIT: DoubleClickTime = DoubleClickTime::Within(500);
const LEFT: ClickSource = ClickSource::Button(MouseButton::Left);
const HERE: ClickPoint = ClickPoint { x: 100, y: 50 };

fn at(milliseconds: u64) -> EventTime {
    static START: OnceLock<EventTime> = OnceLock::new();
    START
        .get_or_init(observe_platform_now)
        .plus(Duration::from_millis(milliseconds))
}

fn count(count: ClickCount) -> u32 {
    count.0.get()
}

#[test]
fn clicks_in_a_row_have_no_upper_limit_but_their_name_does() {
    let mut clicks = MouseClicks::default();
    let names: Vec<_> = (0..5)
        .map(|n| {
            let pressed = clicks.press(LEFT, HERE, at(n * 100), FUZZ, LIMIT);
            assert_eq!(clicks.release(MouseButton::Left, HERE), pressed);
            (count(pressed), pressed.modifier())
        })
        .collect();
    assert_eq!(
        names,
        [
            (1, ""),
            (2, "double-"),
            (3, "triple-"),
            (4, "triple-"),
            (5, "triple-")
        ]
    );
}

#[test]
fn the_time_limit_is_exclusive() {
    for (gap, expected) in [(499, 2), (500, 1)] {
        let mut clicks = MouseClicks::default();
        clicks.press(LEFT, HERE, at(0), FUZZ, LIMIT);
        assert_eq!(
            count(clicks.press(LEFT, HERE, at(gap), FUZZ, LIMIT)),
            expected,
            "{gap} ms"
        );
    }
}

#[test]
fn double_click_time_can_be_t_or_nil() {
    for (value, expected) in [
        (Value::T, DoubleClickTime::Unlimited),
        (Value::NIL, DoubleClickTime::Never),
        (Value::fixnum(-1), DoubleClickTime::Never),
        (Value::fixnum(700), DoubleClickTime::Within(700)),
    ] {
        assert_eq!(DoubleClickTime::from_value(value), expected);
    }
    for (limit, gap, expected) in [
        (DoubleClickTime::Unlimited, 1_000_000, 2),
        (DoubleClickTime::Never, 1, 1),
        (DoubleClickTime::Within(0), 0, 1),
    ] {
        let mut clicks = MouseClicks::default();
        clicks.press(LEFT, HERE, at(0), FUZZ, limit);
        assert_eq!(
            count(clicks.press(LEFT, HERE, at(gap), FUZZ, limit)),
            expected
        );
    }
}

#[test]
fn another_button_place_or_a_wheel_turn_starts_again() {
    let far = ClickPoint { x: 104, y: 50 };
    let near = ClickPoint { x: 103, y: 47 };
    let wheel = ClickSource::Wheel(WheelDirection::Up);
    for (source, place, expected) in [
        (LEFT, near, 2),
        (LEFT, far, 1),
        (ClickSource::Button(MouseButton::Right), HERE, 1),
        (wheel, HERE, 1),
    ] {
        let mut clicks = MouseClicks::default();
        clicks.press(LEFT, HERE, at(0), FUZZ, LIMIT);
        assert_eq!(
            count(clicks.press(source, place, at(10), FUZZ, LIMIT)),
            expected,
            "{source:?} {place:?}"
        );
    }
    let mut clicks = MouseClicks::default();
    clicks.press(wheel, HERE, at(0), FUZZ, LIMIT);
    assert_eq!(count(clicks.press(wheel, HERE, at(10), FUZZ, LIMIT)), 2);
    let down = ClickSource::Wheel(WheelDirection::Down);
    assert_eq!(count(clicks.press(down, HERE, at(20), FUZZ, LIMIT)), 1);
}

#[test]
fn a_click_after_a_drag_is_single() {
    let mut mouse = MouseButtons::default();
    mouse.count(LEFT, HERE, at(0), FUZZ, LIMIT);
    mouse.hold(MouseButton::Left, Value::T, HERE, 4);
    let press = mouse
        .release(MouseButton::Left, HERE)
        .expect("the button was down");
    assert_eq!((press.place, press.line_number_cols), (HERE, Some(4)));
    mouse.end_drag();
    assert_eq!(count(mouse.count(LEFT, HERE, at(10), FUZZ, LIMIT)), 1);
}

#[test]
fn a_release_without_a_press_is_no_event() {
    let mut mouse = MouseButtons::default();
    assert_eq!(mouse.release(MouseButton::Left, HERE), None);
    mouse.count(LEFT, HERE, at(0), FUZZ, LIMIT);
    mouse.hold(MouseButton::Left, Value::T, HERE, 0);
    assert_eq!(mouse.release(MouseButton::Right, HERE), None);
    assert!(mouse.release(MouseButton::Left, HERE).is_some());
    assert_eq!(mouse.release(MouseButton::Left, HERE), None);
}

#[test]
fn a_drag_begins_at_the_fuzz() {
    let to = |x| ClickPoint { x, y: 50 };
    assert!(!FUZZ.dragged(HERE, to(102)));
    assert!(FUZZ.dragged(HERE, to(103)));
    assert!(ClickFuzz::new(0).dragged(HERE, HERE));
    assert!(ClickFuzz::new(-1).dragged(HERE, HERE));
    assert_eq!(FUZZ.in_characters(), ClickFuzz::new(0));
}

#[test]
fn a_wheel_turn_goes_the_way_of_its_larger_part() {
    use WheelDirection::*;
    for (x, y, expected) in [
        (0.0, 1.0, Up),
        (0.0, -1.0, Down),
        (2.0, 1.0, Left),
        (-2.0, 1.0, Right),
    ] {
        assert_eq!(WheelDirection::of_delta(x, y), expected);
    }
}

#[test]
fn drag_tracking_suppresses_until_release_or_next_press() {
    let mut mouse = MouseButtons::default();
    assert!(!mouse.is_drag_suppressed());

    mouse.suppress_drag_after_chrome_resize();
    assert!(mouse.is_drag_suppressed());
    assert!(mouse.take_drag_suppression());
    assert!(!mouse.is_drag_suppressed());
    assert!(!mouse.take_drag_suppression());

    // A fresh button press clears any prior chrome-resize suppression.
    mouse.suppress_drag_after_chrome_resize();
    mouse.hold(MouseButton::Left, Value::T, HERE, 0);
    assert!(!mouse.is_drag_suppressed());

    // Command-loop start reset clears suppression as well.
    mouse.suppress_drag_after_chrome_resize();
    mouse.reset_drag_tracking();
    assert!(!mouse.is_drag_suppressed());
}

#[test]
fn pixel_scroll_coalescer_accumulates_sub_line_steps_and_preserves_remainder() {
    let mut mouse = MouseButtons::default();
    let policy = PixelScrollCoalescePolicy::IndependentAxes {
        col_width: 8.0,
        line_height: 16.0,
    };
    // Sub-line deltas (< 16px) are absorbed while coalescing is enabled.
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, -6.0, policy),
        CoalescedScroll::Absorbed
    );
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, -6.0, policy),
        CoalescedScroll::Absorbed
    );
    // Crossing 16px (-18px total) emits 1 line (-16.0 consumed) and keeps -2.0 remainder.
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, -6.0, policy),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: -16.0,
            },
            secondary: None,
        }
    );
    // Remaining -2.0 + -14.0 = -16.0 crosses the next line immediately without double-counting.
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, -14.0, policy),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: -16.0,
            },
            secondary: None,
        }
    );
    // A horizontal step meeting col_width=8 is not blocked by a sub-threshold
    // vertical component (10 < 16); vertical remainder stays intact.
    assert_eq!(
        mouse.coalesce_pixel_scroll(9.0, 10.0, policy),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Left,
                line_count: Some(1),
                pixel_x: 8.0,
                pixel_y: 0.0,
            },
            secondary: None,
        }
    );
    // Adding 6px vertical reaches 16px using the preserved 10px vertical remainder.
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, 6.0, policy),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Up,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: 16.0,
            },
            secondary: None,
        }
    );
    // Diagonal input crossing both thresholds emits both ready axes and retains
    // only fractional remainders (so a follow-up (1, 0) never replays vertical).
    mouse.reset_pixel_scroll();
    assert_eq!(
        mouse.coalesce_pixel_scroll(24.0, 16.0, policy),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Left,
                line_count: Some(3),
                pixel_x: 24.0,
                pixel_y: 0.0,
            },
            secondary: Some(CoalescedScrollStep {
                direction: WheelDirection::Up,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: 16.0,
            }),
        }
    );
    assert_eq!(
        mouse.coalesce_pixel_scroll(1.0, 0.0, policy),
        CoalescedScroll::Absorbed
    );
    // Uncoalesced mode emits sub-line deltas immediately with `line_count: None`.
    assert_eq!(
        mouse.coalesce_pixel_scroll(1.5, -4.25, PixelScrollCoalescePolicy::Uncoalesced),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: None,
                pixel_x: 1.5,
                pixel_y: -4.25,
            },
            secondary: None,
        }
    );
}

#[test]
fn ns_touchpad_coalescer_matches_gnu_nsterm_threshold_payload_and_acceleration() {
    let mut mouse = MouseButtons::default();
    let policy = PixelScrollCoalescePolicy::NsTouchpad {
        line_height: 30.0,
        accelerate: true,
        delta_factor: 1.0,
        emission: NsTouchpadEmission::WholeLines,
    };
    // Exact threshold (30px) stays absorbed (`abs(totalDeltaY) > lineHeight`).
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, -30.0, policy),
        CoalescedScroll::Absorbed
    );
    // Crossing by 2px (-32px total) emits full accumulated delta (-32.0) and retains -2.0.
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, -2.0, policy),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: -32.0,
            },
            secondary: None,
        }
    );
    // Remainder -2 + -28 = -30 stays absorbed; +(-1) = -31 emits.
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, -28.0, policy),
        CoalescedScroll::Absorbed
    );
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, -1.0, policy),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: -31.0,
            },
            secondary: None,
        }
    );
    // Diagonal scroll emits only the dominant axis and zeroes the orthogonal axis.
    mouse.reset_pixel_scroll();
    assert_eq!(
        mouse.coalesce_pixel_scroll(32.0, -40.0, policy),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: -40.0,
            },
            secondary: None,
        }
    );
    // Orthogonal horizontal accumulator was cleared, so +10px stays absorbed.
    assert_eq!(
        mouse.coalesce_pixel_scroll(10.0, 0.0, policy),
        CoalescedScroll::Absorbed
    );
    // Multi-line burst clamps to 1 line when `ns-use-mwheel-acceleration` is nil.
    mouse.reset_pixel_scroll();
    let unaccelerated = PixelScrollCoalescePolicy::NsTouchpad {
        line_height: 30.0,
        accelerate: false,
        delta_factor: 1.0,
        emission: NsTouchpadEmission::WholeLines,
    };
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, -65.0, unaccelerated),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: -65.0,
            },
            secondary: None,
        }
    );
}

#[test]
fn release_chrome_consumes_drag_suppression() {
    let mut mouse = MouseButtons::default();
    mouse.suppress_drag_after_chrome_resize();
    assert!(mouse.is_drag_suppressed());
    let _ = mouse.release_chrome(MouseButton::Left, ClickPoint::new(12.0, 4.0));
    assert!(!mouse.is_drag_suppressed());
}

#[test]
fn ns_touchpad_counts_lines_for_every_delta_without_coalescing() {
    let mut mouse = MouseButtons::default();
    // What coalescing kept is not added to the first event without it.
    let coalesced = PixelScrollCoalescePolicy::NsTouchpad {
        line_height: 16.0,
        accelerate: true,
        delta_factor: 1.0,
        emission: NsTouchpadEmission::WholeLines,
    };
    assert_eq!(
        mouse.coalesce_pixel_scroll(0.0, 11.0, coalesced),
        CoalescedScroll::Absorbed
    );
    let mut push = |x, y, accelerate| {
        let policy = PixelScrollCoalescePolicy::NsTouchpad {
            line_height: 16.0,
            accelerate,
            delta_factor: 1.0,
            emission: NsTouchpadEmission::EveryDelta,
        };
        match mouse.coalesce_pixel_scroll(x, y, policy) {
            CoalescedScroll::Emit {
                primary,
                secondary: None,
            } => (
                primary.direction,
                primary.line_count,
                primary.pixel_x,
                primary.pixel_y,
            ),
            other => panic!("every delta makes one event: {other:?}"),
        }
    };
    use WheelDirection::{Down, Left, Right, Up};
    // Nothing is carried over: two deltas of 15 are two events of 0 lines.
    assert_eq!(push(0.0, 15.0, true), (Up, Some(0), 0.0, 15.0));
    assert_eq!(push(0.0, 15.0, true), (Up, Some(0), 0.0, 15.0));
    assert_eq!(push(0.0, -800.0, true), (Down, Some(50), 0.0, -800.0));
    assert_eq!(push(0.0, -800.0, false), (Down, Some(1), 0.0, -800.0));
    // The line height counts columns too, and the minor axis is dropped.
    assert_eq!(push(40.0, 2.0, true), (Left, Some(2), 40.0, 0.0));
    assert_eq!(push(-20.0, 20.0, true), (Up, Some(1), 0.0, 20.0));
    assert_eq!(push(-21.0, 20.0, true), (Right, Some(1), -21.0, 0.0));
}

#[test]
fn ns_touchpad_applies_delta_factor_only_after_line_counting() {
    let mut mouse = MouseButtons::default();
    // Uncoalesced with factor 2.0: -15px stays 0 lines (not 1), payload scales to -30.0.
    assert_eq!(
        mouse.coalesce_pixel_scroll(
            0.0,
            -15.0,
            PixelScrollCoalescePolicy::NsTouchpad {
                line_height: 16.0,
                accelerate: true,
                delta_factor: 2.0,
                emission: NsTouchpadEmission::EveryDelta,
            },
        ),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(0),
                pixel_x: 0.0,
                pixel_y: -30.0,
            },
            secondary: None,
        }
    );
    // Coalesced with factor 0.5: -32px still crosses 30px (1 line) and reports -16.0.
    assert_eq!(
        mouse.coalesce_pixel_scroll(
            0.0,
            -32.0,
            PixelScrollCoalescePolicy::NsTouchpad {
                line_height: 30.0,
                accelerate: true,
                delta_factor: 0.5,
                emission: NsTouchpadEmission::WholeLines,
            },
        ),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: -16.0,
            },
            secondary: None,
        }
    );
    // Negative and zero factors scale only the pixel payload; direction and
    // line count still follow the unscaled delta (GNU `nsterm.m:7854-7924`).
    mouse.reset_pixel_scroll();
    assert_eq!(
        mouse.coalesce_pixel_scroll(
            0.0,
            -32.0,
            PixelScrollCoalescePolicy::NsTouchpad {
                line_height: 30.0,
                accelerate: true,
                delta_factor: -0.5,
                emission: NsTouchpadEmission::WholeLines,
            },
        ),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: 16.0,
            },
            secondary: None,
        }
    );
    mouse.reset_pixel_scroll();
    assert_eq!(
        mouse.coalesce_pixel_scroll(
            0.0,
            -32.0,
            PixelScrollCoalescePolicy::NsTouchpad {
                line_height: 30.0,
                accelerate: true,
                delta_factor: 0.0,
                emission: NsTouchpadEmission::WholeLines,
            },
        ),
        CoalescedScroll::Emit {
            primary: CoalescedScrollStep {
                direction: WheelDirection::Down,
                line_count: Some(1),
                pixel_x: 0.0,
                pixel_y: 0.0,
            },
            secondary: None,
        }
    );
}
