use super::*;
use neomacs_display_protocol::frame_time::observe_platform_now;
use neomacs_display_protocol::{
    Color, FrameGlyphBuffer, ScrollBarContent, ScrollBarPart, ScrollBarThumbLength,
};

const TRACK: f32 = 720.0;
const TRACK_TOP: f32 = 30.0;
const WHOLE: i64 = 24_000;

/// The bar of a 36-line window on 1000 lines of 24 characters.
fn bar(toolkit: ScrollBarToolkit, position: i64) -> FrameGlyphBuffer {
    bar_at(toolkit, position, TRACK_TOP)
}

fn bar_at(toolkit: ScrollBarToolkit, position: i64, top: f32) -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::new();
    let thumb = ScrollBarThumb::place(
        toolkit,
        ScrollBarAxis::Vertical,
        ScrollBarContent {
            position,
            portion: 36 * 24,
            whole: WHOLE,
        },
        ScrollBarThumbLength::WindowLines(36),
        TRACK,
    );
    frame.add_scroll_bar(
        ScrollBarAxis::Vertical,
        640.0,
        top,
        16.0,
        TRACK,
        thumb,
        Color::BLACK,
        Color::WHITE,
    );
    frame
}

fn track(frame: &FrameGlyphBuffer) -> ScrollBarTrack {
    frame
        .glyphs
        .iter()
        .find_map(ScrollBarTrack::of)
        .expect("the frame has a bar")
}

/// The buffer position Lisp scrolls to.
fn target(event: ScrollBarEvent) -> i64 {
    event.ratio.portion * WHOLE / event.ratio.whole
}

#[test]
fn a_gtk_press_on_the_trough_brings_the_thumb_to_the_pointer() {
    let frame = bar(ScrollBarToolkit::Gtk, 0);
    let now = observe_platform_now();
    let (grab, event) = ScrollBarGrab::press(
        ScrollBarToolkit::Gtk,
        MouseButton::Left,
        false,
        track(&frame),
        TRACK_TOP + TRACK * 2.0 / 3.0,
        now,
    );
    let event = event.expect("the press scrolls");
    assert_eq!(event.part(), ScrollBarPart::Handle);
    let expected = WHOLE * 2 / 3;
    assert!(
        (target(event) - expected).abs() < WHOLE / 50,
        "{event:?} scrolls to {}",
        target(event)
    );
    assert_eq!(
        grab.release().map(|event| (event.part(), event.ratio)),
        Some((ScrollBarPart::EndScroll, ScrollBarRatio::default()))
    );
}

#[test]
fn every_toolkit_drags_the_thumb_by_the_pixel_it_was_taken_at() {
    for toolkit in [
        ScrollBarToolkit::Gtk,
        ScrollBarToolkit::Cocoa,
        ScrollBarToolkit::Win32,
    ] {
        let frame = bar(toolkit, 0);
        let at = TRACK_TOP + 10.0;
        let (mut grab, event) = ScrollBarGrab::press(
            toolkit,
            MouseButton::Left,
            false,
            track(&frame),
            at,
            observe_platform_now(),
        );
        assert_eq!(event, None, "{toolkit:?}: taking the thumb does not scroll");
        assert_eq!(grab.release(), None, "{toolkit:?}: nothing to end yet");
        let half = grab.motion(at + 340.0).expect("the drag scrolls");
        assert_eq!(half.part(), ScrollBarPart::Handle);
        assert!(
            (target(half) - WHOLE / 2).abs() < WHOLE / 20,
            "{toolkit:?}: {half:?} scrolls to {}",
            target(half)
        );
        let back = grab.motion(at).expect("the drag scrolls back");
        assert_eq!(target(back), 0, "{toolkit:?}");
        let above = grab.motion(-500.0).expect("the pointer may leave the bar");
        assert_eq!(target(above), 0, "{toolkit:?}");
        let end = grab.motion(5_000.0).expect("the pointer may leave the bar");
        assert!(target(end) * 100 >= WHOLE * 95, "{toolkit:?}: {end:?}");
    }
}

#[test]
fn cocoa_and_w32_page_towards_the_pointer_and_repeat() {
    for toolkit in [ScrollBarToolkit::Cocoa, ScrollBarToolkit::Win32] {
        let frame = bar(toolkit, 0);
        let now = observe_platform_now();
        let pointer = TRACK_TOP + 400.0;
        let (mut grab, event) = ScrollBarGrab::press(
            toolkit,
            MouseButton::Left,
            false,
            track(&frame),
            pointer,
            now,
        );
        assert_eq!(
            event.map(|event| event.part()),
            Some(ScrollBarPart::BelowHandle)
        );
        assert_eq!(grab.repeat(now, &frame.glyphs), None, "not yet");
        let due = grab.repeat_due().expect("a held button repeats");
        assert_eq!(
            grab.repeat(due, &frame.glyphs).map(|event| event.part()),
            Some(ScrollBarPart::BelowHandle)
        );
        // The thumb reached the pointer.
        let arrived = bar(toolkit, WHOLE * 400 / 720);
        let due = grab.repeat_due().expect("it repeats again");
        assert_eq!(grab.repeat(due, &arrived.glyphs), None, "{toolkit:?}");
        assert_eq!(grab.release(), None, "{toolkit:?} has no end event");
    }
}

#[test]
fn gtk_pages_with_shift_or_the_middle_button() {
    let frame = bar(ScrollBarToolkit::Gtk, WHOLE / 2);
    for (button, shift) in [(MouseButton::Left, true), (MouseButton::Middle, false)] {
        let (_, event) = ScrollBarGrab::press(
            ScrollBarToolkit::Gtk,
            button,
            shift,
            track(&frame),
            TRACK_TOP + 5.0,
            observe_platform_now(),
        );
        let event = event.expect("a page");
        assert_eq!(event.part(), ScrollBarPart::AboveHandle);
        assert_eq!(event.ratio, ScrollBarRatio::default());
    }
}

#[test]
fn a_bar_takes_a_button_it_has_no_use_for() {
    let frame = bar(ScrollBarToolkit::Cocoa, 0);
    let (mut grab, event) = ScrollBarGrab::press(
        ScrollBarToolkit::Cocoa,
        MouseButton::Right,
        false,
        track(&frame),
        TRACK_TOP + 400.0,
        observe_platform_now(),
    );
    assert_eq!(event, None);
    assert_eq!(grab.motion(TRACK_TOP), None);
    assert_eq!(grab.repeat_due(), None);
    assert_eq!(grab.release(), None);
}

#[test]
fn a_repeat_ends_with_the_bar() {
    let frame = bar(ScrollBarToolkit::Gtk, 0);
    let (mut grab, _) = ScrollBarGrab::press(
        ScrollBarToolkit::Gtk,
        MouseButton::Middle,
        false,
        track(&frame),
        TRACK_TOP + 400.0,
        observe_platform_now(),
    );
    let due = grab.repeat_due().expect("it repeats");
    assert_eq!(grab.repeat(due, &[]), None);
    assert_eq!(grab.repeat_due(), None);
}

/// Redisplay can move the window under a pointer that stays where it is.
#[test]
fn a_held_pointer_keeps_its_place_in_the_frame_when_the_bar_moves() {
    let toolkit = ScrollBarToolkit::Cocoa;
    let (mut grab, event) = ScrollBarGrab::press(
        toolkit,
        MouseButton::Left,
        false,
        track(&bar(toolkit, 0)),
        TRACK_TOP + 400.0,
        observe_platform_now(),
    );
    assert_eq!(
        event.map(|event| event.part()),
        Some(ScrollBarPart::BelowHandle)
    );
    // The bar starts 300 pixels lower now, so the pointer is 100 pixels into
    // the track, on the thumb.
    let moved = bar_at(toolkit, WHOLE * 95 / 720, TRACK_TOP + 300.0);
    let due = grab.repeat_due().expect("it repeats");
    assert_eq!(grab.repeat(due, &moved.glyphs), None);
    assert_eq!(grab.repeat_due(), None, "Cocoa stops at the thumb");
}
