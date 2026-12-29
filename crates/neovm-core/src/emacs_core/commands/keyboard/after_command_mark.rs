//! What GNU `command_loop_1` does with the mark after a command
//! (`src/keyboard.c:1597-1649`).
//!
//! When the current buffer's mark is active, the step ends a
//! one-command `transient-mark-mode`, then either deactivates the mark or
//! offers the region as the PRIMARY selection and runs `activate-mark-hook`.
//!
//! GNU calls few Lisp functions here: `deactivate-mark`,
//! `region-extract-function`, `gui-set-selection` and the two hooks. The rest
//! is C reading variables, so redefining `region-active-p`,
//! `display-selections-p` or `memq` has no effect on it.

use crate::emacs_core::builtins;
use crate::emacs_core::error::Flow;
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::command_loop::CommandLoopSymbol;
use crate::emacs_core::intern::WellKnown;
use crate::emacs_core::value::Value;
use neovm_edit::buffer::BufferId;

/// The current buffer as GNU records it before `pre-command-hook`:
/// `prev_buffer`, `prev_modiff` and `last_pt` (`src/keyboard.c:1476-1479`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct BeforeCommand {
    buffer: Option<BufferId>,
    modiff: i64,
    point: i64,
}

impl BeforeCommand {
    pub(crate) fn capture(eval: &Context) -> Self {
        let buffer = eval.edit.buffers.current_buffer_id();
        Self {
            buffer,
            modiff: Self::current_modiff(eval),
            point: buffer.map_or(0, |id| eval.apfp_point(id)),
        }
    }

    fn current_modiff(eval: &Context) -> i64 {
        eval.edit
            .buffers
            .current_buffer()
            .map_or(0, |buffer| buffer.modified_tick())
    }

    /// GNU `last_point_position`.
    pub(crate) fn point(self) -> i64 {
        self.point
    }

    /// GNU `current_buffer == prev_buffer`.
    pub(crate) fn is_current_buffer(self, eval: &Context) -> bool {
        self.buffer == eval.edit.buffers.current_buffer_id()
    }

    /// GNU `MODIFF != prev_modiff`, for the buffer that is current now.
    pub(crate) fn modiff_differs(self, eval: &Context) -> bool {
        self.modiff != Self::current_modiff(eval)
    }
}

/// Which regions `select-active-regions` offers as the PRIMARY selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectActiveRegions {
    Never,
    /// Any region while `transient-mark-mode` is non-nil.
    Always,
    /// Only a region made temporarily active, as by the mouse or by
    /// shift-selection: `transient-mark-mode` is `(only . OLDVAL)`.
    OnlyTemporary,
}

impl SelectActiveRegions {
    fn current(eval: &Context) -> Self {
        let value = eval.visible_variable_value_or_nil_by_id(WellKnown::SelectActiveRegions.id());
        if value.is_nil() {
            Self::Never
        } else if value == Value::symbol(WellKnown::Only) {
            Self::OnlyTemporary
        } else {
            Self::Always
        }
    }

    fn admits(self, transient_mark_mode: Value) -> bool {
        match self {
            Self::Never => false,
            Self::Always => transient_mark_mode.is_truthy(),
            Self::OnlyTemporary => {
                transient_mark_mode.is_cons()
                    && transient_mark_mode.cons_car() == Value::symbol(WellKnown::Only)
            }
        }
    }
}

/// Run the after-command mark step for the current buffer.
pub(crate) fn finish_command_mark(eval: &mut Context, before: BeforeCommand) -> Result<(), Flow> {
    if eval
        .visible_variable_value_or_nil_by_id(WellKnown::MarkActive.id())
        .is_nil()
    {
        return Ok(());
    }

    expire_one_command_transient_mark_mode(eval);

    if eval
        .visible_variable_value_or_nil_by_id(CommandLoopSymbol::DeactivateMark.id())
        .is_truthy()
    {
        // With `select-active-regions`, this also sets PRIMARY.
        if eval.should_invoke_preloaded_lisp(CommandLoopSymbol::DeactivateMark.id()) {
            eval.apply(
                Value::from_sym_id(CommandLoopSymbol::DeactivateMark.id()),
                vec![],
            )?;
        }
    } else {
        if region_updates_primary(eval)? {
            select_region(eval)?;
        }
        // Read after the selection step: its hooks can edit or switch too.
        if !before.is_current_buffer(eval) || before.modiff_differs(eval) {
            builtins::builtin_run_hook_with_args(
                eval,
                &[Value::symbol(WellKnown::ActivateMarkHook)],
            )?;
        }
    }

    eval.assign_by_id(WellKnown::SavedRegionSelection.id(), Value::NIL);
    Ok(())
}

/// `transient-mark-mode` set to `only` lasts for the next command: it becomes
/// `identity` after this one and nil after that one.
fn expire_one_command_transient_mark_mode(eval: &mut Context) {
    let id = WellKnown::TransientMarkMode.id();
    let mode = eval.visible_variable_value_or_nil_by_id(id);
    if mode == Value::symbol(WellKnown::Identity) {
        eval.assign_by_id(id, Value::NIL);
    } else if mode == Value::symbol(WellKnown::Only) {
        eval.assign_by_id(id, Value::symbol(WellKnown::Identity));
    }
}

/// Whether the active region becomes the PRIMARY selection after this command.
fn region_updates_primary(eval: &mut Context) -> Result<bool, Flow> {
    if !frame_has_selections(eval)? {
        return Ok(false);
    }
    // `mark-active` can be set before the mark is (GNU bug#7044).
    let mark_is_set = eval
        .edit
        .buffers
        .current_buffer()
        .is_some_and(|buffer| buffer.mark_marker().buffer_id().is_some());
    if !mark_is_set {
        return Ok(false);
    }
    let mode = eval.visible_variable_value_or_nil_by_id(WellKnown::TransientMarkMode.id());
    if !SelectActiveRegions::current(eval).admits(mode) {
        return Ok(false);
    }
    let command = eval.visible_variable_value_or_nil_by_id(CommandLoopSymbol::ThisCommand.id());
    let inhibiting =
        eval.visible_variable_value_or_nil_by_id(WellKnown::SelectionInhibitUpdateCommands.id());
    Ok(builtins::builtin_memq_2(eval, command, inhibiting)?.is_nil())
}

/// A window system has selections; a terminal has them when the user asked
/// for it and the terminal said that it can set them.
fn frame_has_selections(eval: &mut Context) -> Result<bool, Flow> {
    if crate::emacs_core::display::builtin_window_system(eval, &[])?.is_truthy() {
        return Ok(true);
    }
    if eval
        .visible_variable_value_or_nil_by_id(WellKnown::TtySelectActiveRegions.id())
        .is_nil()
    {
        return Ok(false);
    }
    let can_set = crate::emacs_core::terminal::pure::builtin_terminal_parameter(
        eval,
        &[Value::NIL, Value::symbol(WellKnown::XtermSetSelection)],
    )?;
    Ok(can_set.is_truthy())
}

fn select_region(eval: &mut Context) -> Result<(), Flow> {
    let extract = eval.visible_variable_value_or_nil_by_id(WellKnown::RegionExtractFunction.id());
    let text = eval.apply(extract, vec![Value::NIL])?;
    let roots = eval.save_vm_roots();
    eval.push_vm_frame_root(text);
    let result = publish_region_text(eval, text);
    eval.restore_vm_roots(roots);
    result
}

/// TEXT is rooted by the caller.
fn publish_region_text(eval: &mut Context, text: Value) -> Result<(), Flow> {
    let length = builtins::builtin_length_1(eval, text)?;
    // Do not set an empty selection.
    if length.as_fixnum().is_some_and(|length| length > 0) {
        eval.apply(
            Value::symbol(WellKnown::GuiSetSelection),
            vec![Value::symbol(WellKnown::Primary), text],
        )?;
    }
    builtins::builtin_run_hook_with_args(
        eval,
        &[Value::symbol(WellKnown::PostSelectRegionHook), text],
    )?;
    Ok(())
}
