use super::*;

/// 1000 lines of 24 characters, the window on the first 36 of them.
fn content(position: i64) -> ScrollBarContent {
    ScrollBarContent {
        position,
        portion: 36 * 24,
        whole: 24_000,
    }
}

fn vertical(toolkit: ScrollBarToolkit, position: i64, track: f32) -> ScrollBarThumb {
    ScrollBarThumb::place(
        toolkit,
        ScrollBarAxis::Vertical,
        content(position),
        ScrollBarThumbLength::WindowLines(36),
        track,
    )
}

/// The buffer position Lisp takes from a ratio (`scroll-bar-scale`).
fn scaled(ratio: ScrollBarRatio, whole: i64) -> i64 {
    ratio.portion * whole / ratio.whole
}

#[test]
fn a_gtk_bar_reports_the_position_it_shows() {
    for position in [0, 240, 12_000, 23_000] {
        let thumb = vertical(ScrollBarToolkit::Gtk, position, 720.0);
        let back = scaled(thumb.ratio_at(thumb.start, 720.0), 24_000);
        assert!(
            (back - position).abs() <= 1,
            "{position} came back as {back}: {thumb:?}"
        );
    }
}

#[test]
fn a_gtk_bar_uses_the_units_of_its_adjustment() {
    let thumb = vertical(ScrollBarToolkit::Gtk, 0, 720.0);
    // 36 lines of 30 characters in 24000 + 1080.
    let page = (1080.0 / 25_080.0 * 9_999_999.0) as i64;
    assert_eq!(
        thumb.scale,
        ScrollBarScale::Adjustment {
            lower: 1,
            upper: 10_000_000,
            page
        }
    );
    assert_eq!(
        thumb.ratio_at(0.0, 720.0),
        ScrollBarRatio {
            portion: 1,
            whole: 10_000_000 - page
        }
    );
    let bottom = thumb.ratio_at(720.0 - thumb.size, 720.0);
    assert_eq!(bottom.portion, bottom.whole);
}

#[test]
fn a_gtk_thumb_without_the_adjustment_shows_the_portion() {
    let thumb = ScrollBarThumb::place(
        ScrollBarToolkit::Gtk,
        ScrollBarAxis::Vertical,
        ScrollBarContent {
            position: 0,
            portion: 50,
            whole: 100,
        },
        ScrollBarThumbLength::Portion,
        400.0,
    );
    assert!((thumb.size - 200.0).abs() < 0.01, "{thumb:?}");
}

#[test]
fn cocoa_and_w32_report_pixels_of_the_track() {
    for (toolkit, range) in [
        (ScrollBarToolkit::Cocoa, 700),
        (ScrollBarToolkit::Win32, 715),
    ] {
        let thumb = vertical(toolkit, 0, 720.0);
        assert_eq!(
            thumb.ratio_at(163.7, 720.0),
            ScrollBarRatio {
                portion: 163,
                whole: range
            }
        );
    }
}

#[test]
fn a_horizontal_bar_reports_columns_in_pixels() {
    let content = ScrollBarContent {
        position: 400,
        portion: 800,
        whole: 2001,
    };
    let place = |toolkit| {
        ScrollBarThumb::place(
            toolkit,
            ScrollBarAxis::Horizontal,
            content,
            ScrollBarThumbLength::Portion,
            800.0,
        )
    };
    let gtk = place(ScrollBarToolkit::Gtk);
    let ratio = gtk.ratio_at(gtk.start, 800.0);
    assert!((ratio.portion - 400).abs() <= 1, "{ratio:?}");
    assert_eq!(ratio.whole, 1200);
    let cocoa = place(ScrollBarToolkit::Cocoa);
    assert_eq!(
        cocoa.ratio_at(200.0, 800.0),
        ScrollBarRatio {
            portion: 500,
            whole: 2001
        }
    );
}

#[test]
fn a_bar_that_shows_everything_has_a_thumb_of_the_whole_track() {
    let empty = ScrollBarContent {
        position: 0,
        portion: 0,
        whole: 0,
    };
    let place = |toolkit| {
        ScrollBarThumb::place(
            toolkit,
            ScrollBarAxis::Vertical,
            empty,
            ScrollBarThumbLength::Portion,
            300.0,
        )
    };
    for toolkit in [
        ScrollBarToolkit::Gtk,
        ScrollBarToolkit::Cocoa,
        ScrollBarToolkit::Win32,
    ] {
        let thumb = place(toolkit);
        assert_eq!((thumb.start, thumb.size), (0.0, 300.0), "{toolkit:?}");
    }
    let ratio = place(ScrollBarToolkit::Gtk).ratio_at(0.0, 300.0);
    assert_eq!(ratio.portion, ratio.whole);
}

#[test]
fn each_action_has_the_part_of_its_axis() {
    use ScrollBarAction::{End, MoveThumb, Page};
    use ScrollBarDirection::{Backward, Forward};
    let part = |axis, action| -> &'static str {
        ScrollBarEvent {
            window: DisplayWindowId::new(1),
            axis,
            toolkit: ScrollBarToolkit::Gtk,
            action,
            ratio: ScrollBarRatio::default(),
        }
        .part()
        .into()
    };
    let actions = [Page(Backward), MoveThumb, Page(Forward), End];
    assert_eq!(
        actions.map(|action| part(ScrollBarAxis::Vertical, action)),
        ["above-handle", "handle", "below-handle", "end-scroll"]
    );
    assert_eq!(
        actions.map(|action| part(ScrollBarAxis::Horizontal, action)),
        [
            "before-handle",
            "horizontal-handle",
            "after-handle",
            "end-scroll"
        ]
    );
}
