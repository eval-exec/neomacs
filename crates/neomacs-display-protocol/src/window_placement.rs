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
    /// Leave this axis unchanged on the native window (or keep any pending
    /// placement on this axis).
    Keep,
    /// From the display's left or top edge to the window's left or top edge.
    /// Negative values are off that edge of the display.
    Near(i32),
    /// From the display's right or bottom edge to the window's right or
    /// bottom edge. Negative values are inside the display.
    Far(i32),
}

impl WindowEdgeOffset {
    /// Overlay `next` onto `self`, keeping `self` when `next` is [`Self::Keep`].
    pub const fn merge(self, next: Self) -> Self {
        match next {
            Self::Keep => self,
            other => other,
        }
    }

    /// True when this axis counts from the display's far edge.
    pub const fn is_far(self) -> bool {
        matches!(self, Self::Far(_))
    }

    /// True when this axis leaves the native window's current coordinate alone.
    pub const fn is_keep(self) -> bool {
        matches!(self, Self::Keep)
    }

    /// The coordinate of the window's near edge, for a display that ends at
    /// `display_end` and an outer window `extent` pixels long.
    pub fn resolve(self, display_end: i32, extent: u32) -> i32 {
        self.resolve_with_current(0, display_end, extent)
    }

    /// The coordinate of the window's near edge, using `current` when this
    /// axis is [`Self::Keep`].
    pub fn resolve_with_current(self, current: i32, display_end: i32, extent: u32) -> i32 {
        match self {
            Self::Keep => current,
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

    /// Overlay `next` onto `self` axis by axis so a [`WindowEdgeOffset::Keep`]
    /// axis preserves whatever `self` requested.
    pub const fn merge(self, next: Self) -> Self {
        Self {
            left: self.left.merge(next.left),
            top: self.top.merge(next.top),
        }
    }

    /// The position, when it does not depend on the window or the display.
    pub const fn fixed(self) -> Option<(i32, i32)> {
        match (self.left, self.top) {
            (WindowEdgeOffset::Near(x), WindowEdgeOffset::Near(y)) => Some((x, y)),
            _ => None,
        }
    }

    /// True when either axis counts from a far edge of the display.
    pub const fn has_far_edge(self) -> bool {
        self.left.is_far() || self.top.is_far()
    }

    pub fn resolve(self, display_end: (i32, i32), outer_size: (u32, u32)) -> (i32, i32) {
        self.resolve_with_current((0, 0), display_end, outer_size)
    }

    pub fn resolve_with_current(
        self,
        current: (i32, i32),
        display_end: (i32, i32),
        outer_size: (u32, u32),
    ) -> (i32, i32) {
        (
            self.left
                .resolve_with_current(current.0, display_end.0, outer_size.0),
            self.top
                .resolve_with_current(current.1, display_end.1, outer_size.1),
        )
    }
}

#[cfg(test)]
#[path = "window_placement/tests/window_placement_test.rs"]
mod tests;
