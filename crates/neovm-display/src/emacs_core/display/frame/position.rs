//! Decode Lisp frame-position intent before resolving it against geometry.
//!
//! GNU frame.c uses the same forms in gui_figure_window_size and
//! gui_set_frame_parameters. In particular, (+ -10) is NOT the same as -10.

use crate::emacs_core::window_cmds::expect_int;
use crate::window::{Frame, FrameId, FrameManager};
use neomacs_display_protocol::{WindowEdgeOffset, WindowPlacement};
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::value::Value;

/// A validated position request, not a resolved parent-local coordinate.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FramePositionSpec(PositionKind);

#[derive(Clone, Copy, Debug)]
enum PositionKind {
    Absolute(i32),
    /// Signed displacement from the parent's far edge, less the child extent.
    FarEdge(i64),
    Proportional(f64),
}

/// Integer coordinate contracts differ between GNU's public frame APIs.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FrameCoordinateOrigin {
    /// Negative values are offsets from the right/bottom edge.
    SignedEdges,
    /// Negative values remain outside the left/top edge.
    Absolute,
}

impl FramePositionSpec {
    fn signed_edges(offset: i32) -> Self {
        Self(if offset < 0 {
            PositionKind::FarEdge(i64::from(offset))
        } else {
            PositionKind::Absolute(offset)
        })
    }

    /// Strict integer API admission, unlike permissive frame-parameter parsing.
    pub(crate) fn from_coordinate(
        value: Value,
        origin: FrameCoordinateOrigin,
    ) -> Result<Self, Flow> {
        let offset = i32::try_from(expect_int(&value)?).map_err(|_| {
            signal(
                LispCondition::ArgsOutOfRange,
                vec![
                    value,
                    Value::fixnum(i64::from(i32::MIN)),
                    Value::fixnum(i64::from(i32::MAX)),
                ],
            )
        })?;
        Ok(match origin {
            FrameCoordinateOrigin::SignedEdges => Self::signed_edges(offset),
            FrameCoordinateOrigin::Absolute => Self(PositionKind::Absolute(offset)),
        })
    }

    pub(crate) fn from_lisp(value: Value) -> Option<Self> {
        // Mirror GNU `src/frame.c:1655, 1669, 1673, 5320, 5328, 5343, 5351`:
        // frame position operators are matched by identity (`EQ (val, Qminus)`
        // / `EQ (XCAR (val), Qplus)` / `EQ (XCAR (val), Qminus)`), never by
        // symbol name, so uninterned `(make-symbol "-")` / `(make-symbol "+")`
        // are not interpreted as frame offsets.
        let kind = if let Some(integer) = value.as_int() {
            return Some(Self::signed_edges(i32::try_from(integer).ok()?));
        } else if neovm_value::value::eq_value(&value, &Value::symbol("-")) {
            PositionKind::FarEdge(0)
        } else if value.is_cons() && value.cons_cdr().is_cons() {
            let offset = i32::try_from(value.cons_cdr().cons_car().as_int()?).ok()?;
            let op = value.cons_car();
            if neovm_value::value::eq_value(&op, &Value::symbol("+")) {
                PositionKind::Absolute(offset)
            } else if neovm_value::value::eq_value(&op, &Value::symbol("-")) && offset != i32::MIN {
                PositionKind::FarEdge(-i64::from(offset))
            } else {
                return None;
            }
        } else {
            let fraction = value.as_float().filter(|v| (0.0..=1.0).contains(v))?;
            PositionKind::Proportional(fraction)
        };
        Some(Self(kind))
    }

    fn far_edge_offset(self) -> Option<i32> {
        match self.0 {
            PositionKind::FarEdge(offset) => i32::try_from(offset).ok(),
            PositionKind::Absolute(_) | PositionKind::Proportional(_) => None,
        }
    }

    fn resolve(self, parent_extent: Option<u32>, child_extent: u32) -> i64 {
        match self.0 {
            PositionKind::Absolute(offset) => i64::from(offset),
            PositionKind::FarEdge(offset) => parent_extent.map_or(offset, |parent| {
                i64::from(parent) - i64::from(child_extent) + offset
            }),
            PositionKind::Proportional(fraction) => {
                // No desktop workarea is available here for top-level frames.
                // Preserve the existing zero default in that case; native
                // top-level placement remains the platform host's concern.
                let available = parent_extent
                    .unwrap_or(child_extent)
                    .saturating_sub(child_extent);
                (fraction * f64::from(available)) as i64
            }
        }
    }
}

/// What to ask of the native window of a top-level `frame`, or `None` when it
/// should stay where it is.
///
/// GNU's `gui_set_frame_parameters_1` (src/frame.c) takes an edge that was
/// not given from `f->left_pos` or `f->top_pos`, and `gui_figure_window_size`
/// starts from zero for a new frame, which is what a new frame holds here.
/// A proportional edge needs the workarea; it does not move the window yet.
pub(crate) fn window_placement(
    frame: &Frame,
    left: Option<FramePositionSpec>,
    top: Option<FramePositionSpec>,
) -> Option<WindowPlacement> {
    if left.is_none() && top.is_none() {
        return None;
    }
    let edge = |spec: Option<FramePositionSpec>, pending_far: Option<i32>, current: i64| match spec
        .map(|spec| spec.0)
    {
        None => pending_far
            .map(WindowEdgeOffset::Far)
            .or_else(|| i32::try_from(current).ok().map(WindowEdgeOffset::Near)),
        Some(PositionKind::Absolute(offset)) => Some(WindowEdgeOffset::Near(offset)),
        Some(PositionKind::FarEdge(offset)) => {
            i32::try_from(offset).ok().map(WindowEdgeOffset::Far)
        }
        Some(PositionKind::Proportional(_)) => None,
    };
    Some(WindowPlacement {
        left: edge(left, frame.pending_far_edge_offsets.left, frame.left_pos)?,
        top: edge(top, frame.pending_far_edge_offsets.top, frame.top_pos)?,
    })
}

/// Window placement corresponding to `frame`'s current position, preserving any
/// unconfirmed far-edge offset on either axis.
pub(crate) fn current_window_placement(frame: &Frame) -> Option<WindowPlacement> {
    let axis = |pending_far: Option<i32>, current: i64| {
        pending_far
            .map(WindowEdgeOffset::Far)
            .or_else(|| i32::try_from(current).ok().map(WindowEdgeOffset::Near))
    };
    Some(WindowPlacement {
        left: axis(frame.pending_far_edge_offsets.left, frame.left_pos)?,
        top: axis(frame.pending_far_edge_offsets.top, frame.top_pos)?,
    })
}

/// Resolve only after size/font changes, then publish numeric parent-local
/// coordinates. Renderers never have to interpret Lisp position expressions.
///
/// Returns true when the resolved placement differs from the frame's previous
/// one. Callers that own the evaluator must then mark the frame for redisplay:
/// a GUI child frame's placement only reaches the compositor through the next
/// published display state, and a position-only change leaves the redisplay
/// signature untouched.  GNU instead moves the native window inside the same
/// call (`set_frame_offset_hook`, src/frame.c:5366-5369); Neomacs composites
/// child frames itself, so the publish is the move.
///
/// The far-edge position of a top-level frame is an estimate from the monitor
/// snapshot and the last reported window decorations.  The native window
/// resolves the same offset itself ([`window_placement`]) and reports back.
pub(crate) fn apply_frame_position(
    frames: &mut FrameManager,
    fid: FrameId,
    left: Option<FramePositionSpec>,
    top: Option<FramePositionSpec>,
) -> bool {
    let Some(frame) = frames.get(fid) else {
        return false;
    };
    let parent = frame
        .parent_frame
        .as_frame_id()
        .map(FrameId)
        .and_then(|id| frames.get(id));
    // GNU `x_calc_absolute_position` (`src/xterm.c:27539, 27570-27572`):
    // child-frame negative/fractional coordinates resolve against the parent's
    // native dimensions (`FRAME_PIXEL_WIDTH/HEIGHT (p)`), excluding
    // client-drawn external bars.
    let parent_width = parent.map(crate::window::Frame::native_width_px);
    let far_edge = |spec: &FramePositionSpec| matches!(spec.0, PositionKind::FarEdge(_));
    let is_top_level_gui = parent.is_none() && frame.effective_window_system().is_some();
    let display_end = if is_top_level_gui
        && (left.as_ref().is_some_and(far_edge) || top.as_ref().is_some_and(far_edge))
    {
        crate::emacs_core::display::desktop::display_end(
            &neovm_eval::emacs_core::builtins::neomacs_monitor_info_snapshot(),
        )
    } else {
        None
    };
    let insets = frame.native_frame_insets;
    let own_width = if parent.is_some() {
        frame.native_width_px()
    } else {
        frame.width.saturating_add(insets.horizontal())
    };
    let resolved_left = left.map(|spec| {
        let extent = parent_width.or(display_end.filter(|_| far_edge(&spec)).map(|end| end.0));
        spec.resolve(extent, own_width)
    });
    let parent_height = parent.map(crate::window::Frame::native_height_px);
    let own_height = if parent.is_some() {
        frame.native_height_px()
    } else {
        frame.height.saturating_add(insets.vertical())
    };
    let resolved_top = top.map(|spec| {
        let extent = parent_height.or(display_end.filter(|_| far_edge(&spec)).map(|end| end.1));
        spec.resolve(extent, own_height)
    });
    let frame = frames
        .get_mut(fid)
        .expect("position target was just resolved");
    let moved = resolved_left.is_some_and(|left| frame.left_pos != left)
        || resolved_top.is_some_and(|top| frame.top_pos != top);
    frame.record_position(resolved_left, resolved_top);
    if is_top_level_gui {
        if let Some(spec) = left {
            frame.pending_far_edge_offsets.left = spec.far_edge_offset();
        }
        if let Some(spec) = top {
            frame.pending_far_edge_offsets.top = spec.far_edge_offset();
        }
    } else {
        frame.pending_far_edge_offsets.clear();
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::FramePositionSpec;
    use neovm_value::value::Value;

    #[test]
    fn from_lisp_matches_frame_position_operators_by_eq_not_name() {
        let _eval = crate::test_utils::unit_context();
        let uninterned_minus = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("-"));
        let uninterned_plus = Value::from_sym_id(neovm_value::intern::make_uninterned_symbol("+"));

        let far = FramePositionSpec::from_lisp(Value::symbol("-")).expect("interned '-'");
        assert_eq!(far.resolve(Some(80), 20), 60);
        assert!(
            FramePositionSpec::from_lisp(uninterned_minus).is_none(),
            "uninterned \"-\" must not parse as far-edge position"
        );

        let plus_10 =
            FramePositionSpec::from_lisp(Value::list(vec![Value::symbol("+"), Value::fixnum(10)]))
                .expect("interned '(+ 10)");
        assert_eq!(plus_10.resolve(Some(80), 20), 10);
        assert!(
            FramePositionSpec::from_lisp(Value::list(vec![uninterned_plus, Value::fixnum(10)]))
                .is_none(),
            "uninterned \"+\" in cons must not parse as absolute position"
        );

        let minus_10 =
            FramePositionSpec::from_lisp(Value::list(vec![Value::symbol("-"), Value::fixnum(10)]))
                .expect("interned '(- 10)");
        assert_eq!(minus_10.resolve(Some(80), 20), 50);
        assert!(
            FramePositionSpec::from_lisp(Value::list(vec![uninterned_minus, Value::fixnum(10)]))
                .is_none(),
            "uninterned \"-\" in cons must not parse as far-edge offset"
        );
    }

    #[test]
    fn apply_frame_position_resolves_child_vertical_specs_against_parent_native_height() {
        use super::{FrameCoordinateOrigin, apply_frame_position};
        use crate::window::DisplayFrameManagerExt;
        use neovm_edit::buffer::BufferId;
        use neovm_eval::emacs_core::eval::data::window_state::FrameManager;

        crate::test_utils::init_test_tracing();
        let mut mgr = FrameManager::new();
        let parent_id = mgr.create_frame("parent", 672, 675, BufferId(1));
        {
            let parent = mgr.get_mut(parent_id).expect("parent");
            parent.tool_bar_height = 41;
            parent.tab_bar_height = 22;
        }
        let child_id = mgr.create_frame("child", 200, 100, BufferId(1));
        {
            let child = mgr.get_mut(child_id).expect("child");
            child.parent_frame = Value::make_frame(parent_id.0);
        }

        // Parent native height is 675 - 41 = 634 (tab bar stays inside native).
        let neg_y = FramePositionSpec::from_coordinate(
            Value::fixnum(-36),
            FrameCoordinateOrigin::SignedEdges,
        )
        .expect("signed -36");
        assert!(apply_frame_position(&mut mgr, child_id, None, Some(neg_y)));
        assert_eq!(mgr.get(child_id).expect("child").top_pos, 634 - 100 - 36);

        let frac_y = FramePositionSpec::from_lisp(Value::make_float(0.5)).expect("fraction 0.5");
        assert!(apply_frame_position(&mut mgr, child_id, None, Some(frac_y)));
        assert_eq!(mgr.get(child_id).expect("child").top_pos, (634 - 100) / 2);
    }
}
