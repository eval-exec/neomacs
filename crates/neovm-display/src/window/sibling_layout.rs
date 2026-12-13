//! Pure sibling-layout arithmetic for one window split.
//!
//! Laying a parent's children out along the split axis needs only each child's
//! current rectangle, its two `window-size-fixed` extents, its GNU
//! `window-normal-size` shares, and the axis step size -- yet the arithmetic
//! used to be written directly against `&mut [Window]`. That coupling made the
//! hardest part of window layout the part hardest to test, and it is the one
//! place that cannot survive a `children: Vec<Window>` -> `Vec<WindowId>` flip
//! unchanged, because arena children cannot be borrowed mutably while their
//! siblings are read.
//!
//! So the math lives here instead, over [`ChildExtent`] values that a caller
//! gathers before touching the tree. `sibling_bounds` and
//! `sibling_bounds_with_step` are total functions of their inputs: gather
//! extents, drop the borrow, compute, write the rectangles back.

use super::{Rect, SplitDirection};

/// Step unit in pixels along each split axis (`char-size` in GNU
/// `window--resize-child-windows`, `lisp/window.el:3132-3134`).
///
/// On TTY (`char_width = char_height = 1.0`) or when `window-resize-pixelwise`
/// is non-nil, the step is 1 px. On GUI with default `window-resize-pixelwise`
/// (`nil`), stepping by the frame cell dimensions moves whole lines/columns
/// rather than splitting an odd line into fractional pixels across siblings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AxisStepPx {
    pub horizontal: i64,
    pub vertical: i64,
}

impl AxisStepPx {
    pub(crate) const PIXELWISE: Self = Self {
        horizontal: 1,
        vertical: 1,
    };

    pub(crate) fn from_cell_size(char_width: f32, char_height: f32) -> Self {
        Self {
            horizontal: (char_width.max(1.0).round() as i64).max(1),
            vertical: (char_height.max(1.0).round() as i64).max(1),
        }
    }

    fn for_direction(self, direction: SplitDirection) -> i64 {
        match direction {
            SplitDirection::Horizontal => self.horizontal.max(1),
            SplitDirection::Vertical => self.vertical.max(1),
        }
    }
}

/// Everything sibling layout needs to know about one child window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ChildExtent {
    /// The child's rectangle before the redistribution.
    pub bounds: Rect,
    /// `window-size-fixed` width in columns; 0 when the width may flex.
    pub fixed_width_cols: usize,
    /// `window-size-fixed` height in lines; 0 when the height may flex.
    pub fixed_height_lines: usize,
    /// GNU `w->normal_cols` (`window-normal-size w t`), if known (`(0.0, 1.0]`).
    pub normal_cols: Option<f64>,
    /// GNU `w->normal_lines` (`window-normal-size w nil`), if known (`(0.0, 1.0]`).
    pub normal_lines: Option<f64>,
}

impl ChildExtent {
    /// The child's extent along `direction`, clamped to a whole non-negative
    /// pixel count.
    fn current(&self, direction: SplitDirection) -> i64 {
        match direction {
            SplitDirection::Horizontal => self.bounds.width,
            SplitDirection::Vertical => self.bounds.height,
        }
        .round()
        .max(0.0) as i64
    }

    /// Whether this child refuses to flex along `direction`.
    fn is_fixed(&self, direction: SplitDirection) -> bool {
        let fixed_cells = match direction {
            SplitDirection::Horizontal => self.fixed_width_cols,
            SplitDirection::Vertical => self.fixed_height_lines,
        };
        fixed_cells > 0
    }

    /// Stored GNU normal size along `direction`, if finite and positive.
    fn normal_size(&self, direction: SplitDirection) -> Option<f64> {
        let val = match direction {
            SplitDirection::Horizontal => self.normal_cols?,
            SplitDirection::Vertical => self.normal_lines?,
        };
        (val.is_finite() && val > 0.0).then_some(val)
    }
}

/// The axis `children` are already laid out along, inferred from the first two
/// siblings: children that differ in `x` sit side by side, anything else is
/// stacked. `None` when there is no pair to compare.
pub(crate) fn detect_direction(children: &[ChildExtent]) -> Option<SplitDirection> {
    let (first, second) = (children.first()?, children.get(1)?);
    Some(if (first.bounds.x - second.bounds.x).abs() > 0.1 {
        SplitDirection::Horizontal
    } else {
        SplitDirection::Vertical
    })
}

/// The rectangles `children` should occupy inside `parent`, in child order,
/// using 1-pixel steps.
#[cfg(test)]
pub(crate) fn sibling_bounds(parent: Rect, children: &[ChildExtent]) -> Vec<Rect> {
    sibling_bounds_with_step(parent, children, AxisStepPx::PIXELWISE)
}

/// The rectangles `children` should occupy inside `parent`, in child order,
/// stepping by `step` along the split axis like GNU `window--resize-child-windows`
/// (`lisp/window.el:3101-3284`).
///
/// The returned vector always has one rectangle per child, so a caller can zip
/// it straight back over the siblings it gathered the extents from.
pub(crate) fn sibling_bounds_with_step(
    parent: Rect,
    children: &[ChildExtent],
    step: AxisStepPx,
) -> Vec<Rect> {
    let Some(direction) = detect_direction(children) else {
        // No pair to infer an axis from: a lone child inherits the parent's
        // rectangle verbatim, unrounded, and an empty parent lays out nothing.
        return children.iter().map(|_| parent).collect();
    };

    let step_px = step.for_direction(direction);
    match direction {
        SplitDirection::Horizontal => {
            let widths = sizes_preserving_fixed(parent.width, children, direction, step_px);
            let mut edge = parent.x.round();
            widths
                .into_iter()
                .map(|width| {
                    let rect = Rect::new(edge, parent.y.round(), width, parent.height.round());
                    edge += width;
                    rect
                })
                .collect()
        }
        SplitDirection::Vertical => {
            let heights = sizes_preserving_fixed(parent.height, children, direction, step_px);
            let mut edge = parent.y.round();
            heights
                .into_iter()
                .map(|height| {
                    let rect = Rect::new(parent.x.round(), edge, parent.width.round(), height);
                    edge += height;
                    rect
                })
                .collect()
        }
    }
}

/// Split `total` into `n` whole pixels as evenly as possible, handing the
/// remainder to the leading children one pixel at a time.
fn distributed_sizes(total: f32, n: usize) -> Vec<f32> {
    let total_px = total.round().max(0.0) as i64;
    let n = n as i64;
    let base = total_px / n;
    let remainder = total_px % n;
    (0..n)
        .map(|idx| (base + i64::from(idx < remainder)) as f32)
        .collect()
}

/// Resolve each child's normal proportion along `direction`.
///
/// Uses stored GNU `window-normal-size` values whenever every child carries a
/// valid share that partitions the parent (`sum ≈ 1.0`), falling back to
/// current-extent proportions for synthetic callers without normal sizes.
fn resolve_child_normals(
    children: &[ChildExtent],
    current: &[i64],
    direction: SplitDirection,
) -> Vec<f64> {
    let stored: Option<Vec<f64>> = children
        .iter()
        .map(|child| child.normal_size(direction))
        .collect();
    if let Some(normals) = stored {
        let sum: f64 = normals.iter().sum();
        if (0.95..=1.05).contains(&sum) {
            return normals;
        }
    }
    let total_current: i64 = current.iter().sum();
    if total_current > 0 {
        let denom = total_current as f64;
        current.iter().map(|&sz| sz as f64 / denom).collect()
    } else {
        let share = 1.0 / (children.len().max(1) as f64);
        vec![share; children.len()]
    }
}

/// Split `total` along `direction`, holding every fixed-size child at the size
/// it already has and distributing the delta among flexible children using GNU
/// Emacs's `window--resize-child-windows` greedy normal-size algorithm
/// (`lisp/window.el:3177-3264`):
///
/// - Each eligible child is scored by `(new_pixel / parent_total) - normal_size`.
/// - When growing (`delta > 0`), each step of `min(remaining, step_px)` goes to
///   the child with the strictly smallest score, scanning LAST -> FIRST so ties
///   break toward the bottom/right child.
/// - When shrinking (`delta < 0`), each step of `min(room, step_px, remaining)`
///   is taken from the child with the strictly largest score, scanning LAST ->
///   FIRST so ties also break toward the bottom/right child.
///
/// Falls back to an even split whenever the fixed children alone would fill
/// `total`, or when flexible children have no current size yet.
fn sizes_preserving_fixed(
    total: f32,
    children: &[ChildExtent],
    direction: SplitDirection,
    step_px: i64,
) -> Vec<f32> {
    let total_px = total.round().max(0.0) as i64;
    let mut sizes: Vec<i64> = children
        .iter()
        .map(|child| child.current(direction))
        .collect();
    let mut flexible = Vec::new();
    let mut fixed_total: i64 = 0;
    let mut flexible_current_total: i64 = 0;

    for (idx, child) in children.iter().enumerate() {
        let current = sizes[idx];
        if child.is_fixed(direction) {
            fixed_total += current;
        } else {
            flexible.push(idx);
            flexible_current_total += current;
        }
    }

    if flexible.is_empty() || fixed_total >= total_px {
        return distributed_sizes(total, children.len());
    }

    let flexible_total = total_px - fixed_total;
    if flexible_current_total <= 0 {
        // Nothing to scale in proportion to: share the slack out evenly.
        let mut out: Vec<f32> = sizes.iter().map(|&s| s as f32).collect();
        let flexible_sizes = distributed_sizes(flexible_total as f32, flexible.len());
        for (idx, size) in flexible.into_iter().zip(flexible_sizes) {
            out[idx] = size;
        }
        return out;
    }

    let delta = flexible_total - flexible_current_total;
    if delta == 0 {
        return sizes.into_iter().map(|s| s as f32).collect();
    }

    let normals = resolve_child_normals(children, &sizes, direction);
    let parent_total_f = total_px.max(1) as f64;
    let step = step_px.max(1);

    if delta > 0 {
        let mut remaining = delta;
        while remaining > 0 {
            let mut best: Option<(usize, f64)> = None;
            for &idx in flexible.iter().rev() {
                let score = (sizes[idx] as f64 / parent_total_f) - normals[idx];
                if best.is_none_or(|(_, best_val)| score < best_val) {
                    best = Some((idx, score));
                }
            }
            let Some((best_idx, _)) = best else {
                break;
            };
            let gain = remaining.min(step);
            sizes[best_idx] += gain;
            remaining -= gain;
        }
    } else {
        let mut remaining = -delta;
        for min_floor in [step, 0] {
            while remaining > 0 {
                let mut best: Option<(usize, f64, i64)> = None;
                for &idx in flexible.iter().rev() {
                    let room = (sizes[idx] - min_floor).max(0);
                    if room <= 0 {
                        continue;
                    }
                    let score = (sizes[idx] as f64 / parent_total_f) - normals[idx];
                    if best.is_none_or(|(_, best_val, _)| score > best_val) {
                        best = Some((idx, score, room));
                    }
                }
                let Some((best_idx, _, room)) = best else {
                    break;
                };
                let loss = room.min(step).min(remaining);
                sizes[best_idx] -= loss;
                remaining -= loss;
            }
            if remaining == 0 {
                break;
            }
        }
    }

    sizes.into_iter().map(|s| s as f32).collect()
}

#[cfg(test)]
#[path = "sibling_layout/tests/sibling_layout_test.rs"]
mod tests;
