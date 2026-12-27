//! Reconcile a restored tree through `window.el`'s canonical resize planner.
//!
//! Delegates to [`crate::emacs_core::window_cmds::resize_planner`] so
//! `set-window-configuration`, `delete-other-windows-internal`, and
//! `set-frame-size` all share one typed implementation.

use super::*;
use crate::emacs_core::window_cmds::resize_planner::{
    UnchangedAxisPolicy, reconcile_root_window_to_bounds,
};
use crate::window::DisplayFrameExt;
use neovm_value::display_vocab::FrameId;

pub(super) fn reconcile(
    eval: &mut crate::emacs_core::eval::Context,
    frame_id: FrameId,
) -> EvalResult {
    let Some(target) = eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| frame.restored_window_configuration_root_bounds())
    else {
        return Ok(Value::NIL);
    };
    if !reconcile_root_window_to_bounds(
        eval,
        frame_id,
        target,
        UnchangedAxisPolicy::SkipIfUnchanged,
    )? && let Some(frame) = eval.frame_manager_mut().get_mut(frame_id)
    {
        frame.reconcile_restored_window_configuration_geometry();
    }
    Ok(Value::NIL)
}
