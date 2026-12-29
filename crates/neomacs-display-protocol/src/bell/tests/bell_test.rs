use super::*;
use crate::frame_chrome::{ChromeBandRequest, FrameChrome, FrameSize};
use crate::presentation_origin::BufferModiff;
use crate::types::DisplayWindowId;

const LINE: f32 = 16.0;
const BORDER: f32 = 2.0;

fn add_window(frame: &mut FrameGlyphBuffer, id: i64, bounds: Rect, is_minibuffer: bool) {
    frame.add_window_info(
        DisplayWindowId::new(id),
        1,
        1,
        1,
        1,
        BufferModiff::default(),
        bounds.x,
        bounds.y,
        bounds.width,
        bounds.height,
        0.0,
        0.0,
        0.0,
        !is_minibuffer,
        is_minibuffer,
        LINE,
        String::new(),
        String::new(),
        false,
    );
}

/// A frame 100 wide with a window of LINES lines over a minibuffer line,
/// inside a border and below BANDS.
fn frame(lines: f32, bands: &[(FrameChromeKind, f32)]) -> FrameGlyphBuffer {
    let chrome_height: f32 = bands.iter().map(|(_, height)| height).sum();
    let height = chrome_height + 2.0 * BORDER + (lines + 1.0) * LINE;
    let mut frame = FrameGlyphBuffer::with_size(100.0, height);
    frame.char_height = LINE;
    frame.frame_chrome = FrameChrome::layout(
        FrameSize::new(100.0, height).unwrap(),
        bands
            .iter()
            .map(|(kind, height)| ChromeBandRequest::empty(*kind, *height))
            .collect(),
    )
    .unwrap();
    let top = chrome_height + BORDER;
    let width = 100.0 - 2.0 * BORDER;
    add_window(
        &mut frame,
        1,
        Rect::new(BORDER, top, width, lines * LINE),
        false,
    );
    add_window(
        &mut frame,
        2,
        Rect::new(BORDER, top + lines * LINE, width, LINE),
        true,
    );
    frame
}

#[test]
fn a_tall_frame_flashes_its_first_and_last_line_inside_the_margins() {
    let bands = [
        (FrameChromeKind::MenuBar, 20.0),
        (FrameChromeKind::TabBar, 18.0),
    ];
    assert_eq!(
        BellFlashAreas::of_frame(&frame(9.0, &bands)),
        Some(BellFlashAreas::Lines {
            top: Rect::new(2.0, 40.0, 96.0, LINE),
            bottom: Rect::new(2.0, 184.0, 96.0, LINE),
        })
    );
}

#[test]
fn a_frame_of_three_lines_flashes_whole_and_the_menu_bar_does_not_count() {
    // 4 border pixels and two lines: 36 is not over 48.
    let short = frame(1.0, &[(FrameChromeKind::MenuBar, 20.0)]);
    assert_eq!(
        BellFlashAreas::of_frame(&short),
        Some(BellFlashAreas::WholeFrame(Rect::new(2.0, 22.0, 96.0, 32.0)))
    );
    // The tab bar is part of GNU's frame height: 54 is over 48.
    let with_tab_bar = frame(1.0, &[(FrameChromeKind::TabBar, 18.0)]);
    assert!(matches!(
        BellFlashAreas::of_frame(&with_tab_bar),
        Some(BellFlashAreas::Lines { .. })
    ));
}

#[test]
fn a_short_frame_flashes_its_tab_bar_too() {
    let short = frame(1.0, &[(FrameChromeKind::TabBar, 10.0)]);
    assert_eq!(
        BellFlashAreas::of_frame(&short),
        Some(BellFlashAreas::WholeFrame(Rect::new(2.0, 2.0, 96.0, 42.0)))
    );
}

#[test]
fn a_frame_without_windows_has_nothing_to_flash() {
    assert_eq!(
        BellFlashAreas::of_frame(&FrameGlyphBuffer::with_size(100.0, 100.0)),
        None
    );
}
