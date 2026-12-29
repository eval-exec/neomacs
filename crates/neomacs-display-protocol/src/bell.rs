//! The bell: what a terminal does when Emacs wants the user's attention.

use crate::frame_chrome::FrameChromeKind;
use crate::frame_glyphs::FrameGlyphBuffer;
use crate::types::Rect;

/// Which of its two bells a terminal rings.
///
/// Every GNU `ring_bell_hook` reads the C variable `visible_bell` itself. Here
/// the evaluator reads it once and the terminal is told which bell to ring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BellStyle {
    /// A sound.
    Audible,
    /// A flash of the screen. A terminal that cannot flash makes the sound.
    Visible,
}

/// What a visible bell inverts on a graphical frame, in frame pixels (GNU
/// `XTflash`, `src/xterm.c:11552-11656`, and `pgtk_flash`,
/// `src/pgtkterm.c:3814-3901`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BellFlashAreas {
    /// The top and the bottom line between the frame's margins.
    Lines { top: Rect, bottom: Rect },
    /// Everything inside the internal border of a frame that is no taller
    /// than three lines.
    WholeFrame(Rect),
}

impl BellFlashAreas {
    /// The areas for FRAME, or `None` if it shows no window.
    ///
    /// The windows fill what GNU computes from the internal border and the top
    /// and bottom margins. The menu and tool bars are not part of GNU's frame
    /// height, because the toolkit draws them.
    #[must_use]
    pub fn of_frame(frame: &FrameGlyphBuffer) -> Option<Self> {
        let windows = frame
            .window_infos
            .iter()
            .map(|info| info.bounds)
            .reduce(|a, b| {
                let (x, y) = (a.x.min(b.x), a.y.min(b.y));
                Rect::new(
                    x,
                    y,
                    a.right().max(b.right()) - x,
                    a.bottom().max(b.bottom()) - y,
                )
            })?;
        let (mut toolkit_height, mut tab_bar_height) = (0.0, 0.0);
        for band in frame.frame_chrome.bands() {
            match band.kind() {
                FrameChromeKind::MenuBar
                | FrameChromeKind::ToolBar
                | FrameChromeKind::CompactBar => toolkit_height += band.bounds().height(),
                FrameChromeKind::TabBar => tab_bar_height += band.bounds().height(),
            }
        }
        let line = frame.char_height;
        Some(if frame.height - toolkit_height > 3.0 * line {
            Self::Lines {
                top: Rect::new(windows.x, windows.y, windows.width, line),
                bottom: Rect::new(windows.x, windows.bottom() - line, windows.width, line),
            }
        } else {
            Self::WholeFrame(Rect::new(
                windows.x,
                windows.y - tab_bar_height,
                windows.width,
                windows.height + tab_bar_height,
            ))
        })
    }

    /// The rectangles to invert. They do not overlap.
    pub fn rects(self) -> impl Iterator<Item = Rect> {
        let (first, second) = match self {
            Self::Lines { top, bottom } => (top, Some(bottom)),
            Self::WholeFrame(all) => (all, None),
        };
        std::iter::once(first).chain(second)
    }
}

#[cfg(test)]
#[path = "bell/tests/bell_test.rs"]
mod tests;
