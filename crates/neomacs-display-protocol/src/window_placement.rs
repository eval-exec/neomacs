//! Where a top-level window goes, before the frontend knows the numbers.
//!
//! GNU measures a negative `left` or `top` from the right or bottom edge of
//! the display to the same edge of the outer window (`XNegative` and
//! `YNegative` in `src/frame.c`). The outer size includes the title bar, so
//! only the owner of the native window can turn such an offset into a
//! coordinate.

/// One coordinate of a window, in the same pixels as the frame's size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowEdgeOffset {
    /// From the display's left or top edge to the window's left or top edge.
    /// Negative values are off that edge of the display.
    Near(i32),
    /// From the display's right or bottom edge to the window's right or
    /// bottom edge. Negative values are inside the display.
    Far(i32),
}

impl WindowEdgeOffset {
    /// The coordinate of the window's near edge, for a display that ends at
    /// `display_end` and an outer window `extent` pixels long.
    pub fn resolve(self, display_end: i32, extent: u32) -> i32 {
        match self {
            Self::Near(offset) => offset,
            Self::Far(offset) => {
                let near = i64::from(display_end) - i64::from(extent) + i64::from(offset);
                near.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
            }
        }
    }
}

/// The requested position of a top-level window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPlacement {
    pub left: WindowEdgeOffset,
    pub top: WindowEdgeOffset,
}

impl WindowPlacement {
    /// The window's left and top edges at `x` and `y`.
    pub const fn at(x: i32, y: i32) -> Self {
        Self {
            left: WindowEdgeOffset::Near(x),
            top: WindowEdgeOffset::Near(y),
        }
    }

    /// The position, when it does not depend on the window or the display.
    pub const fn fixed(self) -> Option<(i32, i32)> {
        match (self.left, self.top) {
            (WindowEdgeOffset::Near(x), WindowEdgeOffset::Near(y)) => Some((x, y)),
            _ => None,
        }
    }

    pub fn resolve(self, display_end: (i32, i32), outer_size: (u32, u32)) -> (i32, i32) {
        (
            self.left.resolve(display_end.0, outer_size.0),
            self.top.resolve(display_end.1, outer_size.1),
        )
    }
}

#[cfg(test)]
#[path = "window_placement/tests/window_placement_test.rs"]
mod tests;
