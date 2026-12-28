//! Window/redisplay hook-running machinery kept in the core command layer
//! (stage-4 E7 R0).
//!
//! The window/frame hook plan, the caller-context save/restore, the redisplay
//! window-change runners and the scroll-function entries bind live window and
//! frame state and Lisp hook values.  Under R0 they stay core-side.  The
//! window-configuration snapshot DATA and its registry stay with the evaluator
//! data layer (S1) and are reached through the evaluator's accessors.
//!
//! Vocabulary follows the E2 display move: frame/window ids and plain records
//! are named through `neovm_value::display_vocab` and the evaluator's
//! `eval::data::window_state` modules, exactly as the live hooks bodies do.

use crate::window::DisplayFrameExt;
use crate::window::DisplayFrameManagerExt;
use crate::window::DisplayWindowExt;
use std::collections::HashMap;

use crate::buffer::LispCharPos1;
use crate::emacs_core::builtins::hooks::{
    MinibufferWindowRestoration, SelectedFrameRestoration, WindowConfigurationRestoreOptions,
    WindowConfigurationSnapshot, make_window_configuration_value, next_window_configuration_serial,
    window_configuration_frame_from_value, window_configuration_parts_from_value,
};
use crate::emacs_core::value::equal_value;
use crate::tagged::SymbolMode;
use neovm_value::error::{
    EvalResult, Flow, LispCondition, expect_args, expect_args_range, expect_max_args, signal,
};
use neovm_value::value::*;

mod redisplay_gnu;
mod window_configuration_geometry;
mod window_configuration_redisplay;

#[cfg(test)]
#[path = "tests/window_configuration_killed_buffer_test.rs"]
mod window_configuration_killed_buffer_tests;

fn expect_optional_live_frame_designator(
    value: &Value,
    eval: &crate::emacs_core::eval::Context,
) -> Result<(), Flow> {
    expect_optional_live_frame_designator_in_state(value, &eval.frame_manager())
}

pub(crate) fn expect_optional_live_frame_designator_in_state(
    value: &Value,
    frames: &crate::window::FrameManager,
) -> Result<(), Flow> {
    if value.is_nil() {
        return Ok(());
    }
    if value.is_frame()
        && let Some(fid) = value.as_frame_id()
        && frames
            .get(neovm_value::display_vocab::FrameId(fid))
            .is_some()
    {
        return Ok(());
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("frame-live-p"), *value],
    ))
}

fn live_windows_for_hook_plan(frame: &crate::window::Frame) -> Vec<LiveWindowHookState> {
    let mut windows = Vec::new();
    for window_id in frame.window_list() {
        let Some(window) = frame.find_window(window_id) else {
            continue;
        };
        let Some(buffer_id) = window.buffer_id() else {
            continue;
        };
        windows.push(LiveWindowHookState {
            window_id,
            buffer_id,
            bounds: *window.bounds(),
        });
    }
    if let Some(minibuffer_window) = frame.minibuffer_window
        && let Some(window) = frame.find_window(minibuffer_window)
        && let Some(buffer_id) = window.buffer_id()
    {
        windows.push(LiveWindowHookState {
            window_id: minibuffer_window,
            buffer_id,
            bounds: *window.bounds(),
        });
    }
    windows
}

fn frame_window_hook_record_from_live_state(
    frame: &crate::window::Frame,
    was_selected_frame: bool,
) -> crate::emacs_core::eval::data::window_state::FrameWindowHookRecord {
    let windows = live_windows_for_hook_plan(frame)
        .into_iter()
        .map(|window| {
            (
                window.window_id,
                crate::emacs_core::eval::data::window_state::WindowHookSnapshot {
                    buffer_id: window.buffer_id,
                    bounds: window.bounds,
                },
            )
        })
        .collect();
    crate::emacs_core::eval::data::window_state::FrameWindowHookRecord {
        windows,
        selected_window: Some(frame.selected_window),
        was_selected_frame,
    }
}

pub(crate) fn run_redisplay_window_change_hooks(
    eval: &mut crate::emacs_core::eval::Context,
) -> EvalResult {
    redisplay_gnu::run(eval)
}

pub(crate) fn expect_optional_live_window_designator(
    value: &Value,
    eval: &crate::emacs_core::eval::Context,
) -> Result<(), Flow> {
    if value.is_nil() {
        return Ok(());
    }
    if value.is_window()
        && let Some(wid) = value.as_window_id()
        && eval
            .frame_manager()
            .is_live_window_id(neovm_edit::emacs_core::display_metrics::WindowId(wid))
    {
        return Ok(());
    }
    Err(signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("window-live-p"), *value],
    ))
}

pub(crate) fn builtin_run_window_configuration_change_hook(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("run-window-configuration-change-hook", &args, 1)?;
    // NOTE: GNU's `run_window_configuration_change_hook` (window.c) does NOT
    // gate on `window--sides-inhibit-check`. That variable is let-bound to t
    // only to suppress `window--check` (the side-window consistency validator,
    // window.el), never the hook. It routinely sits at t in real configs (e.g.
    // Doom), so gating the hook on it wrongly silenced
    // `window-configuration-change-hook' entirely -- winum never renumbered a
    // freshly-opened popup/compile window until an unrelated command forced it
    // (#191). The redisplay driver (run_window_change_functions) is the sole
    // caller and only fires post-op, so there is no re-entrancy to guard.
    if let Some(frame) = args.first() {
        expect_optional_live_frame_designator(frame, eval)?;
    }
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let frame = match args.first().copied().unwrap_or(Value::NIL).kind() {
        ValueKind::Nil => {
            crate::emacs_core::window_cmds::selected_frame_impl(frames, &mut buffers, &[])?
        }
        _value => args.first().copied().unwrap_or(Value::NIL),
    };
    let Some(fid) = frame.as_frame_id() else {
        return Ok(Value::NIL);
    };
    let frame_id = neovm_value::display_vocab::FrameId(fid);
    redisplay_gnu::run_configuration(eval, frame_id)
}

/// Lisp entry (`run-window-scroll-functions`).  Argument validation stays in
/// the commands layer; the hook body is redisplay behavior and lives in
/// display/xdisp with the other GNU `run_window_scroll_functions` callers.
pub(crate) fn builtin_run_window_scroll_functions(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("run-window-scroll-functions", &args, 1)?;
    if let Some(window) = args.first() {
        expect_optional_live_window_designator(window, eval)?;
    }
    let window_arg = args.first().copied().unwrap_or(Value::NIL);
    crate::emacs_core::xdisp::run_window_scroll_functions_for_window(eval, window_arg)
}

#[derive(Clone, Copy)]
struct LiveWindowHookState {
    window_id: neovm_edit::emacs_core::display_metrics::WindowId,
    buffer_id: crate::buffer::BufferId,
    bounds: neovm_edit::emacs_core::display_metrics::Rect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisconnectedWindowPoint {
    PreserveSelectedBuffer,
    PreserveLastSelectedWindow(neovm_edit::emacs_core::display_metrics::WindowId),
    CommitWindowPoint(LispCharPos1),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OutgoingWindowBuffer {
    window_id: neovm_edit::emacs_core::display_metrics::WindowId,
    buffer_id: crate::buffer::BufferId,
    window_start: LispCharPos1,
    window_point: LispCharPos1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReusedWindowHistoryTransition {
    PreserveLiveHistory,
    RecordOutgoingBuffer {
        outgoing: OutgoingWindowBuffer,
        incoming_buffer_id: crate::buffer::BufferId,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SavedWindowBufferRestoration {
    RestoreSaved,
    KeepReusedWindow {
        buffer_id: crate::buffer::BufferId,
        point: LispCharPos1,
    },
    FindSubstitute,
}

/// A restored window whose saved buffer was killed
/// (`Fset_window_configuration`, `src/window.c:7939-7997`).  It records what
/// the configuration saved, because the restore overwrites the leaf.
#[derive(Clone, Copy, Debug)]
struct KilledBufferWindow {
    window: neovm_edit::emacs_core::display_metrics::WindowId,
    saved_buffer: crate::buffer::BufferId,
    saved_start: LispCharPos1,
    saved_point: LispCharPos1,
    saved_dedicated: Value,
    shows: KilledBufferWindowShows,
}

/// What a [`KilledBufferWindow`] shows after the restore.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KilledBufferWindowShows {
    /// The window was live with a live buffer, and keeps it
    /// (`src/window.c:7939-7962`).
    ItsLiveBuffer,
    /// The window gets `other_buffer_safely`'s buffer
    /// (`src/window.c:7964-7997`).
    Substitute,
}

impl KilledBufferWindow {
    /// GNU's entry for a function value of
    /// `window-restore-killed-buffer-windows`: WINDOW, the killed BUFFER, the
    /// saved start and point (`marker-last-position`), the saved dedication,
    /// and t when the window kept its own buffer (`src/window.c:7956-7962,
    /// 7979-7987`).
    fn entry(&self) -> Value {
        Value::list(vec![
            Value::make_window(self.window.0),
            Value::make_buffer(self.saved_buffer),
            Value::fixnum(self.saved_start.as_i64()),
            Value::fixnum(self.saved_point.as_i64()),
            self.saved_dedicated,
            Value::bool_val(self.shows == KilledBufferWindowShows::ItsLiveBuffer),
        ])
    }
}

/// `window-restore-killed-buffer-windows`, tested in the order
/// `Fset_window_configuration` tests it (`src/window.c:7956-7994`):
/// `FUNCTIONP` first, so an fbound symbol such as `delete` names a function
/// here, not the deletion policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KilledBufferWindowPolicy {
    /// A function: report every killed-buffer window to it, delete none.
    Report,
    /// `delete`: try to delete every window that got a substitute.
    DeleteAll,
    /// nil or `dedicated`: try to delete such a window if it was dedicated.
    DeleteDedicated,
    /// Anything else: keep the windows.
    Keep,
}

impl KilledBufferWindowPolicy {
    fn read(eval: &crate::emacs_core::eval::Context) -> Self {
        let value = eval.visible_variable_value_or_nil("window-restore-killed-buffer-windows");
        if neovm_eval::emacs_core::builtins::types::value_is_function(eval, value) {
            Self::Report
        } else if value.is_nil() || value.as_bare_symbol_name() == Some("dedicated") {
            Self::DeleteDedicated
        } else if value.as_bare_symbol_name() == Some("delete") {
            Self::DeleteAll
        } else {
            Self::Keep
        }
    }

    /// Whether a window that got a substitute is a deletion candidate.
    fn deletes(self, saved_dedicated: bool) -> bool {
        match self {
            Self::DeleteAll => true,
            Self::DeleteDedicated => saved_dedicated,
            Self::Report | Self::Keep => false,
        }
    }
}

/// What restoring the saved leaves does to their buffers, in the snapshot's
/// walk order.
#[derive(Debug, Default)]
struct SavedWindowRestorePlan {
    /// A window that gets its live saved buffer while it showed another, or
    /// no, buffer.  GNU drops that buffer from the window's histories
    /// (`src/window.c:7921-7924`).
    installs: Vec<(
        neovm_edit::emacs_core::display_metrics::WindowId,
        crate::buffer::BufferId,
    )>,
    /// The windows whose saved buffer was killed.
    killed: Vec<KilledBufferWindow>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CurrentWindowBuffer {
    buffer_id: crate::buffer::BufferId,
    point: LispCharPos1,
}

/// The one window whose point a restore must NOT take from the snapshot.
///
/// `current-window-configuration` deliberately does not record point in the
/// buffer that was current when it ran ("does not save the value of point in
/// the current buffer", `Fcurrent_window_configuration` docstring,
/// `src/window.c`).  `Fset_window_configuration` honours that by computing
/// `old_point` from the LIVE session before touching anything
/// (`src/window.c:7692-7733`) and writing it back over the window that was
/// selected when the configuration was saved, once the saved tree is installed
/// (`src/window.c:7978-7984`):
///
/// ```c
///   /* Arrange *not* to restore point in the buffer that was
///      current when the window configuration was saved.  */
///   if (EQ (XWINDOW (data->current_window)->contents, new_current_buffer))
///     set_marker_restricted (XWINDOW (data->current_window)->pointm,
///                            make_fixnum (old_point),
///                            XWINDOW (data->current_window)->contents);
/// ```
///
/// Restoring that window's saved point instead rewinds an in-progress session:
/// Helm selects its own window and reads the minibuffer, so every Helm exit
/// restored the selection to wherever it stood when the prompt opened, and the
/// exit action then resolved the wrong source (DIVERGENCES.md 114).
///
/// `Some` carries the whole decision -- window, the buffer that window must
/// still show for the rule to apply, and the live point -- so no call site can
/// apply half of it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LiveCurrentBufferPoint {
    window: neovm_edit::emacs_core::display_metrics::WindowId,
    buffer: crate::buffer::BufferId,
    point: LispCharPos1,
}

impl LiveCurrentBufferPoint {
    /// GNU's `old_point` computation, read from the live session.
    fn read(
        eval: &crate::emacs_core::eval::Context,
        snapshot: &WindowConfigurationSnapshot,
    ) -> Option<LiveCurrentBufferPoint> {
        // `new_current_buffer`: the buffer current at save time, unless it has
        // since been killed (GNU drops it then, and with it the whole rule).
        let saved_current_buffer = snapshot.current_buffer?;
        eval.edit.buffers.get(saved_current_buffer)?;

        let frame = eval.frame_manager().get(snapshot.frame_id)?;
        // A dead saved-selected window has nil contents in GNU, so it can never
        // match `new_current_buffer`; `None` here takes the same branches.
        let saved_selected = frame
            .find_window(snapshot.selected_window)
            .or_else(|| {
                frame
                    .minibuffer_leaf
                    .as_ref()
                    .filter(|window| window.id() == snapshot.selected_window)
            })
            .and_then(|window| match window {
                crate::window::Window::Leaf {
                    buffer_id, point, ..
                } => Some((*buffer_id, *point)),
                crate::window::Window::Internal { .. } => None,
            });
        let saved_selected_shows_it =
            saved_selected.is_some_and(|(buffer_id, _)| buffer_id == saved_current_buffer);

        let live_selected_window = eval
            .frame_manager()
            .selected_frame()
            .map(|frame| frame.selected_window);
        let live_selected_is_saved_selected =
            live_selected_window == Some(snapshot.selected_window);
        let live_selected_buffer = eval.frame_manager().selected_frame().and_then(|frame| {
            frame
                .find_window(frame.selected_window)
                .or(frame.minibuffer_leaf.as_ref())
                .and_then(|window| window.buffer_id())
        });

        let buffer_point = |buffer_id: crate::buffer::BufferId| {
            eval.edit.buffers.get(buffer_id).map(|buffer| {
                LispCharPos1::from_one_based_usize(buffer.point_char_pos().get().saturating_add(1))
            })
        };

        let point = if eval.edit.buffers.current_buffer_id() == Some(saved_current_buffer) {
            if saved_selected_shows_it
                && live_selected_buffer == Some(saved_current_buffer)
                && !live_selected_is_saved_selected
            {
                saved_selected.map(|(_, point)| point)?
            } else {
                buffer_point(saved_current_buffer)?
            }
        } else if saved_selected_shows_it && !live_selected_is_saved_selected {
            saved_selected.map(|(_, point)| point)?
        } else {
            buffer_point(saved_current_buffer)?
        };

        Some(LiveCurrentBufferPoint {
            window: snapshot.selected_window,
            buffer: saved_current_buffer,
            point,
        })
    }

    /// Write the live point back, but only while the restored window really
    /// does show the buffer that was current at save time -- GNU's
    /// `EQ (XWINDOW (data->current_window)->contents, new_current_buffer)`
    /// guard, evaluated against the freshly restored tree.
    fn apply(
        self,
        eval: &mut crate::emacs_core::eval::Context,
        frame_id: neovm_value::display_vocab::FrameId,
    ) {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        let Some(frame) = frames.get_mut(frame_id) else {
            return;
        };
        let window = match frame.find_window_mut(self.window) {
            Some(window) => window,
            None => match frame
                .minibuffer_leaf
                .as_mut()
                .filter(|window| window.id() == self.window)
            {
                Some(window) => window,
                None => return,
            },
        };
        if window.buffer_id() != Some(self.buffer) {
            return;
        }
        crate::window::window_markers::set_window_point_with_marker(
            &mut buffers,
            window,
            self.point,
        );
    }
}

impl OptionalLiveCurrentBufferPoint for Option<LiveCurrentBufferPoint> {
    fn apply(
        self,
        eval: &mut crate::emacs_core::eval::Context,
        frame_id: neovm_value::display_vocab::FrameId,
    ) {
        if let Some(live) = self {
            live.apply(eval, frame_id);
        }
    }
}

trait OptionalLiveCurrentBufferPoint {
    fn apply(
        self,
        eval: &mut crate::emacs_core::eval::Context,
        frame_id: neovm_value::display_vocab::FrameId,
    );
}

fn apply_saved_window_buffer_restoration(
    tree: &mut crate::window::WindowTree,
    current_buffers: &HashMap<
        neovm_edit::emacs_core::display_metrics::WindowId,
        CurrentWindowBuffer,
    >,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
) -> SavedWindowRestorePlan {
    let mut plan = SavedWindowRestorePlan::default();
    tree.for_each_leaf_mut(|window| {
        apply_saved_leaf_buffer_restoration(window, current_buffers, buffers, &mut plan);
    });
    plan
}

fn apply_saved_leaf_buffer_restoration(
    window: &mut crate::window::Window,
    current_buffers: &HashMap<
        neovm_edit::emacs_core::display_metrics::WindowId,
        CurrentWindowBuffer,
    >,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
    plan: &mut SavedWindowRestorePlan,
) {
    match window {
        crate::window::Window::Leaf {
            id,
            buffer_id,
            window_start,
            position_markers,
            point,
            old_point,
            dedicated,
            ..
        } => {
            let restoration = if buffers.get(*buffer_id).is_some() {
                SavedWindowBufferRestoration::RestoreSaved
            } else if let Some(current) = current_buffers.get(id) {
                SavedWindowBufferRestoration::KeepReusedWindow {
                    buffer_id: current.buffer_id,
                    point: current.point,
                }
            } else {
                SavedWindowBufferRestoration::FindSubstitute
            };

            // Read before the restore below overwrites the leaf.
            let substituted = KilledBufferWindow {
                window: *id,
                saved_buffer: *buffer_id,
                saved_start: *window_start,
                saved_point: *point,
                saved_dedicated: *dedicated,
                shows: KilledBufferWindowShows::Substitute,
            };
            match restoration {
                SavedWindowBufferRestoration::RestoreSaved => {
                    if current_buffers.get(id).map(|current| current.buffer_id) != Some(*buffer_id)
                    {
                        plan.installs.push((*id, *buffer_id));
                    }
                }
                SavedWindowBufferRestoration::KeepReusedWindow {
                    buffer_id: current_buffer_id,
                    point: current_point,
                } => {
                    let kept = KilledBufferWindow {
                        shows: KilledBufferWindowShows::ItsLiveBuffer,
                        ..substituted
                    };
                    *buffer_id = current_buffer_id;
                    *window_start = LispCharPos1::ONE;
                    *point = current_point;
                    *old_point = current_point;
                    *position_markers = crate::emacs_core::eval::data::window_state::WindowPositionMarkerState::Detached;
                    crate::window::window_markers::attach_window_position_markers(buffers, window);
                    plan.killed.push(kept);
                }
                SavedWindowBufferRestoration::FindSubstitute => plan.killed.push(substituted),
            }
        }
        crate::window::Window::Internal { .. } => {}
    }
}

/// Give every saved leaf the buffer GNU restores into it, and return what
/// that did to each leaf's buffer.
fn prepare_saved_window_buffer_restoration(
    eval: &mut crate::emacs_core::eval::Context,
    snapshot: &mut WindowConfigurationSnapshot,
) -> SavedWindowRestorePlan {
    let globally_selected_window = eval
        .frame_manager()
        .selected_frame()
        .map(|frame| frame.selected_window);
    let current_buffers = eval
        .frame_manager()
        .get(snapshot.frame_id)
        .map(|frame| {
            frame
                .window_list()
                .into_iter()
                .filter_map(|window_id| {
                    let crate::window::Window::Leaf {
                        buffer_id, point, ..
                    } = frame.find_window(window_id)?
                    else {
                        return None;
                    };
                    let point = if globally_selected_window == Some(window_id) {
                        eval.edit
                            .buffers
                            .get(*buffer_id)
                            .map(|buffer| {
                                LispCharPos1::from_one_based_usize(
                                    buffer.point_char_pos().get().saturating_add(1),
                                )
                            })
                            .unwrap_or(*point)
                    } else {
                        *point
                    };
                    Some((
                        window_id,
                        CurrentWindowBuffer {
                            buffer_id: *buffer_id,
                            point,
                        },
                    ))
                })
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    let mut buffer_view = eval.buffer_manager_view_mut();
    apply_saved_window_buffer_restoration(&mut snapshot.tree, &current_buffers, &mut buffer_view)
}

fn merge_live_window_histories(
    tree: &mut crate::window::WindowTree,
    live_histories: &HashMap<
        neovm_edit::emacs_core::display_metrics::WindowId,
        neovm_value::display_vocab::WindowHistoryState,
    >,
) {
    tree.for_each_leaf_mut(|window| {
        if let crate::window::Window::Leaf { id, history, .. } = window
            && let Some(live_history) = live_histories.get(id)
        {
            *history = live_history.clone();
        }
    });
}

/// What the restore reads from the stored configuration before any Lisp
/// runs.  It holds ids and positions only: the tree itself is copied after the
/// pre-loop, when its markers' positions are final.
struct RestorePrelude {
    frame_id: neovm_value::display_vocab::FrameId,
    live_current_buffer_point: Option<LiveCurrentBufferPoint>,
    /// The saved leaves in saved order, each with the buffer it showed.
    saved_leaves: Vec<(
        neovm_edit::emacs_core::display_metrics::WindowId,
        crate::buffer::BufferId,
    )>,
}

impl RestorePrelude {
    fn read(
        eval: &crate::emacs_core::eval::Context,
        snapshot: &WindowConfigurationSnapshot,
    ) -> Self {
        let saved_leaves = snapshot
            .tree
            .leaf_ids()
            .into_iter()
            .filter_map(|id| match snapshot.tree.find(id) {
                Some(crate::window::Window::Leaf { buffer_id, .. }) => Some((id, *buffer_id)),
                _ => None,
            })
            .collect();
        Self {
            frame_id: snapshot.frame_id,
            live_current_buffer_point: LiveCurrentBufferPoint::read(eval, snapshot),
            saved_leaves,
        }
    }
}

/// GNU's pre-loop in `Fset_window_configuration` (`src/window.c:7754-7769`):
/// before it touches the tree, record the outgoing buffer of every live
/// window that the restore gives another live, non-minibuffer buffer, by
/// `calln (Qrecord_window_buffer, window)`.  GNU tests each saved window
/// against the live session when it reaches it, so a call that changes a
/// later window decides whether that window is recorded; the restore reads
/// the live windows only after the loop.
fn record_reused_window_buffers(
    eval: &mut crate::emacs_core::eval::Context,
    frame_id: neovm_value::display_vocab::FrameId,
    saved_leaves: &[(
        neovm_edit::emacs_core::display_metrics::WindowId,
        crate::buffer::BufferId,
    )],
) -> Result<(), Flow> {
    for &(window_id, saved_buffer_id) in saved_leaves {
        match reused_window_transition(eval, frame_id, window_id, saved_buffer_id) {
            ReusedWindowHistoryTransition::PreserveLiveHistory => {}
            ReusedWindowHistoryTransition::RecordOutgoingBuffer {
                outgoing,
                incoming_buffer_id,
            } => {
                // Through the function cell, so advice and redefinitions
                // take effect, as in `set-window-buffer`.
                let record_window_buffer = neovm_value::intern::intern("record-window-buffer");
                if eval.should_invoke_preloaded_lisp(record_window_buffer) {
                    eval.apply(
                        Value::from_sym_id(record_window_buffer),
                        vec![Value::make_window(outgoing.window_id.0)],
                    )?;
                    continue;
                }
                let run_buffer_list_hook = {
                    let (frames, buffers, minibuffers) =
                        eval.frame_manager_buffer_view_and_minibuffers_mut();
                    crate::emacs_core::window_cmds::record_window_buffer_change_history_in_state(
                        frames,
                        minibuffers,
                        &buffers,
                        frame_id,
                        outgoing.window_id,
                        crate::emacs_core::eval::data::window_state::WindowBufferHistoryChange {
                            outgoing_buffer_id: outgoing.buffer_id,
                            incoming_buffer_id,
                            outgoing_window_start: outgoing.window_start,
                            outgoing_window_point: outgoing.window_point,
                        },
                    )?
                };
                if run_buffer_list_hook {
                    crate::emacs_core::buffer::run_buffer_list_update_hook(eval)?;
                }
            }
        }
    }
    Ok(())
}

/// What the pre-loop does for the saved WINDOW_ID, read from the live
/// session as it stands now (`src/window.c:7762-7765`).
fn reused_window_transition(
    eval: &crate::emacs_core::eval::Context,
    frame_id: neovm_value::display_vocab::FrameId,
    window_id: neovm_edit::emacs_core::display_metrics::WindowId,
    saved_buffer_id: crate::buffer::BufferId,
) -> ReusedWindowHistoryTransition {
    let Some(crate::window::Window::Leaf {
        buffer_id,
        window_start,
        point,
        ..
    }) = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.find_window(window_id))
    else {
        return ReusedWindowHistoryTransition::PreserveLiveHistory;
    };
    if *buffer_id == saved_buffer_id
        || eval.edit.buffers.get(saved_buffer_id).is_none()
        || eval
            .edit
            .buffers
            .pooled_minibuffer(saved_buffer_id)
            .is_some()
    {
        return ReusedWindowHistoryTransition::PreserveLiveHistory;
    }
    let globally_selected_window = eval
        .frame_manager()
        .selected_frame()
        .map(|frame| frame.selected_window);
    let window_point = if globally_selected_window == Some(window_id) {
        eval.edit
            .buffers
            .get(*buffer_id)
            .map(|buffer| {
                LispCharPos1::from_one_based_usize(buffer.point_char_pos().get().saturating_add(1))
            })
            .unwrap_or(*point)
    } else {
        *point
    };
    ReusedWindowHistoryTransition::RecordOutgoingBuffer {
        outgoing: OutgoingWindowBuffer {
            window_id,
            buffer_id: *buffer_id,
            window_start: *window_start,
            window_point,
        },
        incoming_buffer_id: saved_buffer_id,
    }
}

/// A restored live window keeps its live history: the one
/// [`record_reused_window_buffers`] just extended, not the saved one.
fn merge_reused_window_histories(
    eval: &crate::emacs_core::eval::Context,
    snapshot: &mut WindowConfigurationSnapshot,
) {
    let live_histories = eval
        .frame_manager()
        .get(snapshot.frame_id)
        .map(|frame| {
            frame
                .window_list()
                .into_iter()
                .filter_map(|window_id| {
                    frame
                        .find_window(window_id)
                        .and_then(crate::window::Window::history)
                        .cloned()
                        .map(|history| (window_id, history))
                })
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    merge_live_window_histories(&mut snapshot.tree, &live_histories);
}

fn live_window_displays_buffer(
    frames: &crate::window::FrameManager,
    window_id: neovm_edit::emacs_core::display_metrics::WindowId,
    buffer_id: crate::buffer::BufferId,
) -> bool {
    frames
        .lookup_window(window_id)
        .and_then(crate::window::Window::buffer_id)
        == Some(buffer_id)
}

fn disconnected_window_point(
    eval: &crate::emacs_core::eval::Context,
    outgoing: OutgoingWindowBuffer,
) -> DisconnectedWindowPoint {
    let selected_buffer_id = eval
        .frame_manager()
        .selected_frame()
        .and_then(|frame| frame.find_window(frame.selected_window))
        .and_then(crate::window::Window::buffer_id);
    if selected_buffer_id == Some(outgoing.buffer_id) {
        return DisconnectedWindowPoint::PreserveSelectedBuffer;
    }

    let last_selected_window = eval
        .edit
        .buffers
        .get(outgoing.buffer_id)
        .and_then(|buffer| buffer.last_selected_window());
    if let Some(window_id) = last_selected_window
        && window_id != outgoing.window_id
        && live_window_displays_buffer(&eval.frame_manager(), window_id, outgoing.buffer_id)
    {
        return DisconnectedWindowPoint::PreserveLastSelectedWindow(window_id);
    }

    DisconnectedWindowPoint::CommitWindowPoint(outgoing.window_point)
}

/// Disconnect every current root leaf from its buffer before restoring a
/// saved window tree.  This is the neomacs counterpart of GNU
/// `delete_all_child_windows` calling `unshow_buffer` for each outgoing leaf.
fn unshow_frame_root_buffers(
    eval: &mut crate::emacs_core::eval::Context,
    frame_id: neovm_value::display_vocab::FrameId,
) {
    // GNU first swaps the globally selected window's live buffer point into
    // its window marker.  The frame being restored need not be selected.
    if let Some(selected_frame_id) = eval.frame_manager().selected_frame().map(|frame| frame.id) {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        crate::emacs_core::window_cmds::remember_selected_window_point_in_state(
            frames,
            &mut buffers,
            selected_frame_id,
        );
    }

    let outgoing_windows = eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| {
            frame
                .window_list()
                .into_iter()
                .filter_map(|window_id| match frame.find_window(window_id) {
                    Some(crate::window::Window::Leaf {
                        buffer_id,
                        window_start,
                        point,
                        ..
                    }) => Some(OutgoingWindowBuffer {
                        window_id,
                        buffer_id: *buffer_id,
                        window_start: *window_start,
                        window_point: *point,
                    }),
                    Some(crate::window::Window::Internal { .. }) | None => None,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    for outgoing in outgoing_windows {
        let point = disconnected_window_point(eval, outgoing);
        if let Some(buffer) = eval.edit.buffers.get_mut(outgoing.buffer_id) {
            buffer.set_last_window_start(outgoing.window_start.max(LispCharPos1::ONE));
        }

        match point {
            DisconnectedWindowPoint::PreserveSelectedBuffer => {}
            DisconnectedWindowPoint::PreserveLastSelectedWindow(window_id) => {
                debug_assert!(live_window_displays_buffer(
                    &eval.frame_manager(),
                    window_id,
                    outgoing.buffer_id
                ));
            }
            DisconnectedWindowPoint::CommitWindowPoint(window_point) => {
                let byte_pos = eval.edit.buffers.get(outgoing.buffer_id).map(|buffer| {
                    buffer.lisp_pos_to_emacs_byte_pos(window_point.max(LispCharPos1::ONE))
                });
                if let Some(byte_pos) = byte_pos {
                    let _ = eval
                        .edit
                        .buffers
                        .goto_buffer_emacs_byte_pos(outgoing.buffer_id, byte_pos);
                }
            }
        }

        if let Some(buffer) = eval.edit.buffers.get_mut(outgoing.buffer_id)
            && buffer.last_selected_window() == Some(outgoing.window_id)
        {
            buffer.set_last_selected_window(None);
        }
    }
}

fn window_configuration_snapshot_roots(snapshot: &WindowConfigurationSnapshot) -> Value {
    let mut roots = Vec::new();
    snapshot.trace_roots(&mut roots);
    Value::vector(roots)
}

fn normalize_selected_window_point_in_snapshot(
    snapshot: &mut WindowConfigurationSnapshot,
    buffers: &mut neovm_edit::buffer::BufferManagerMut<'_>,
) {
    let selected_buffer_id = snapshot
        .tree
        .find(snapshot.selected_window)
        .or_else(|| {
            snapshot
                .minibuffer_leaf
                .as_ref()
                .filter(|window| window.id() == snapshot.selected_window)
        })
        .and_then(|window| window.buffer_id());
    let Some(buffer_id) = selected_buffer_id else {
        return;
    };
    let Some(point) = buffers
        .get(buffer_id)
        .map(|buffer| buffer.point_char_pos().get().saturating_add(1))
    else {
        return;
    };

    let selected = snapshot.selected_window;
    if let Some(window) = snapshot.tree.find_mut(selected) {
        crate::window::window_markers::set_window_point_with_marker(
            buffers,
            window,
            LispCharPos1::from_one_based_usize(point),
        );
        return;
    }

    if let Some(window) = snapshot
        .minibuffer_leaf
        .as_mut()
        .filter(|window| window.id() == snapshot.selected_window)
    {
        crate::window::window_markers::set_window_point_with_marker(
            buffers,
            window,
            LispCharPos1::from_one_based_usize(point),
        );
    }
}

fn persistent_window_parameter_keys(value: Value) -> Vec<Value> {
    let mut keys = Vec::new();
    let mut cursor = value;
    let mut remaining = 1024;
    while cursor.is_cons() && remaining > 0 {
        let entry = cursor.cons_car();
        if entry.is_cons() && entry.cons_cdr().is_truthy() {
            keys.push(entry.cons_car());
        }
        cursor = cursor.cons_cdr();
        remaining -= 1;
    }
    keys
}

fn window_parameter_is_persistent(
    key: &Value,
    persistent_keys: &[Value],
    symbol_mode: SymbolMode,
) -> bool {
    persistent_keys.iter().any(|persistent| {
        crate::emacs_core::value::eq_value_swp(
            key,
            persistent,
            symbol_mode == SymbolMode::Positioned,
        )
    })
}

fn save_persistent_window_parameters(
    window: &mut crate::window::Window,
    persistent_keys: &[Value],
    symbol_mode: SymbolMode,
) {
    let current = window.parameters().clone();
    let saved = persistent_keys
        .iter()
        .map(|key| {
            let value = current
                .iter()
                .find(|(existing_key, _)| {
                    crate::emacs_core::value::eq_value_swp(
                        existing_key,
                        key,
                        symbol_mode == SymbolMode::Positioned,
                    )
                })
                .map(|(_, value)| *value)
                .unwrap_or(Value::NIL);
            (*key, value)
        })
        .collect();
    *window.parameters_mut() = saved;
}

fn save_snapshot_persistent_window_parameters(
    snapshot: &mut WindowConfigurationSnapshot,
    persistent_parameters: Value,
    symbol_mode: SymbolMode,
) -> Vec<Value> {
    let persistent_keys = persistent_window_parameter_keys(persistent_parameters);
    snapshot.tree.for_each_node_mut(|window| {
        save_persistent_window_parameters(window, &persistent_keys, symbol_mode)
    });
    if let Some(minibuffer) = &mut snapshot.minibuffer_leaf {
        save_persistent_window_parameters(minibuffer, &persistent_keys, symbol_mode);
    }
    persistent_keys
}

fn collect_window_parameters(
    tree: &crate::window::WindowTree,
    out: &mut HashMap<neovm_edit::emacs_core::display_metrics::WindowId, Vec<(Value, Value)>>,
) {
    for id in tree.subtree_ids(tree.root_id()) {
        if let Some(window) = tree.find(id) {
            out.insert(id, window.parameters().clone());
        }
    }
}

fn collect_frame_window_parameters(
    frame: &crate::window::Frame,
) -> HashMap<neovm_edit::emacs_core::display_metrics::WindowId, Vec<(Value, Value)>> {
    let mut parameters = HashMap::new();
    collect_window_parameters(frame.tree(), &mut parameters);
    if let Some(minibuffer) = &frame.minibuffer_leaf {
        parameters.insert(minibuffer.id(), minibuffer.parameters().clone());
    }
    parameters
}

fn merge_restored_window_parameters(
    window: &mut crate::window::Window,
    live_parameters: &HashMap<
        neovm_edit::emacs_core::display_metrics::WindowId,
        Vec<(Value, Value)>,
    >,
    symbol_mode: SymbolMode,
) {
    let saved_parameters = window.parameters().clone();
    let saved_keys = saved_parameters
        .iter()
        .map(|(key, _)| *key)
        .collect::<Vec<_>>();
    let live = live_parameters.get(&window.id());
    let mut merged = live
        .into_iter()
        .flat_map(|params| params.iter().copied())
        .filter(|(key, _)| !window_parameter_is_persistent(key, &saved_keys, symbol_mode))
        .collect::<Vec<_>>();

    for (key, saved_value) in saved_parameters {
        if saved_value.is_nil() {
            if live.is_some_and(|params| {
                params.iter().any(|(live_key, live_value)| {
                    crate::emacs_core::value::eq_value_swp(
                        live_key,
                        &key,
                        symbol_mode == SymbolMode::Positioned,
                    ) && live_value.is_truthy()
                })
            }) {
                merged.insert(0, (key, Value::NIL));
            }
        } else {
            merged.insert(0, (key, saved_value));
        }
    }

    *window.parameters_mut() = merged;
}

fn merge_snapshot_window_parameters(
    snapshot: &mut WindowConfigurationSnapshot,
    live_parameters: &HashMap<
        neovm_edit::emacs_core::display_metrics::WindowId,
        Vec<(Value, Value)>,
    >,
    symbol_mode: SymbolMode,
) {
    snapshot.tree.for_each_node_mut(|window| {
        merge_restored_window_parameters(window, live_parameters, symbol_mode)
    });
    if let Some(minibuffer) = &mut snapshot.minibuffer_leaf {
        merge_restored_window_parameters(minibuffer, live_parameters, symbol_mode);
    }
}

/// GNU `compare_window_configurations` (`src/window.c:9012`) compares the
/// *layout* of two configurations: selected frame, current buffer, window
/// count, and -- per window, in order -- the current-window correspondence,
/// buffer, and geometry/structure.  It deliberately ignores point and scroll.
///
/// neomacs stamps every `current-window-configuration` value with a unique
/// serial, so a raw `equal' (the previous implementation) always returned nil
/// for two distinct-but-identical configurations.  Compare the stored
/// snapshots structurally instead.
fn window_tree_layout_equal(
    tree_a: &crate::window::WindowTree,
    a: neovm_edit::emacs_core::display_metrics::WindowId,
    tree_b: &crate::window::WindowTree,
    b: neovm_edit::emacs_core::display_metrics::WindowId,
) -> bool {
    let (Some(a), Some(b)) = (tree_a.find(a), tree_b.find(b)) else {
        return false;
    };
    window_node_layout_equal(a, b)
        && a.children().len() == b.children().len()
        && a.children()
            .iter()
            .zip(b.children().iter())
            .all(|(x, y)| window_tree_layout_equal(tree_a, *x, tree_b, *y))
}

/// Whether two window nodes were laid out identically, ignoring their
/// children.
fn window_node_layout_equal(a: &crate::window::Window, b: &crate::window::Window) -> bool {
    use crate::window::Window;
    match (a, b) {
        (
            Window::Leaf {
                buffer_id: ba,
                bounds: bounds_a,
                top_line: tla,
                left_col: lca,
                ..
            },
            Window::Leaf {
                buffer_id: bb,
                bounds: bounds_b,
                top_line: tlb,
                left_col: lcb,
                ..
            },
        ) => ba == bb && bounds_a == bounds_b && tla == tlb && lca == lcb,
        (
            Window::Internal {
                direction: da,
                bounds: bounds_a,
                top_line: tla,
                left_col: lca,
                ..
            },
            Window::Internal {
                direction: db,
                bounds: bounds_b,
                top_line: tlb,
                left_col: lcb,
                ..
            },
        ) => da == db && bounds_a == bounds_b && tla == tlb && lca == lcb,
        _ => false,
    }
}

fn window_snapshots_layout_equal(
    a: &WindowConfigurationSnapshot,
    b: &WindowConfigurationSnapshot,
) -> bool {
    a.frame_id == b.frame_id
        && a.current_buffer == b.current_buffer
        // The "current"/selected window must correspond between configurations.
        && a.selected_window == b.selected_window
        && a.minibuffer_window == b.minibuffer_window
        && window_tree_layout_equal(&a.tree, a.tree.root_id(), &b.tree, b.tree.root_id())
        && match (&a.minibuffer_leaf, &b.minibuffer_leaf) {
            (Some(x), Some(y)) => window_node_layout_equal(x, y),
            (None, None) => true,
            _ => false,
        }
}

pub(crate) fn builtin_window_configuration_p(args: &[Value]) -> EvalResult {
    expect_args("window-configuration-p", &args, 1)?;
    // GNU: t exactly for the window-configuration pseudovector -- a pure tag
    // check, independent of the saved contents.
    Ok(Value::bool_val(args[0].is_window_configuration()))
}

pub(crate) fn builtin_window_configuration_frame(args: &[Value]) -> EvalResult {
    expect_args("window-configuration-frame", &args, 1)?;
    window_configuration_frame_from_value(&args[0]).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-configuration-p"), args[0]],
        )
    })
}

pub(crate) fn builtin_window_configuration_equal_p(args: &[Value]) -> EvalResult {
    expect_args("window-configuration-equal-p", &args, 2)?;
    let Some((_, serial_a)) = window_configuration_parts_from_value(&args[0]) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-configuration-p"), args[0]],
        ));
    };
    let Some((_, serial_b)) = window_configuration_parts_from_value(&args[1]) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-configuration-p"), args[1]],
        ));
    };

    // Identical object (or identical serial) is trivially equal.
    if serial_a == serial_b {
        return Ok(Value::T);
    }

    let result = crate::emacs_core::builtins::hooks::with_window_configuration_snapshots(
        serial_a,
        serial_b,
        window_snapshots_layout_equal,
    );

    match result {
        Some(equal) => Ok(Value::bool_val(equal)),
        // Fall back to a structural value comparison if a snapshot was evicted
        // from the bounded side table (very old configurations).
        None => Ok(Value::bool_val(equal_value(&args[0], &args[1], 0))),
    }
}

#[inline(never)]
pub(crate) fn builtin_current_window_configuration(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_max_args("current-window-configuration", &args, 1)?;

    let frame = if let Some(frame) = args.first() {
        crate::emacs_core::window_hooks::expect_optional_live_frame_designator_in_state(
            frame,
            &eval.frame_manager(),
        )?;
        if frame.is_nil() {
            let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
            crate::emacs_core::window_cmds::selected_frame_impl(frames, &mut buffers, &[])?
        } else {
            *frame
        }
    } else {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        crate::emacs_core::window_cmds::selected_frame_impl(frames, &mut buffers, &[])?
    };

    if !frame.is_frame() {
        return Ok(make_window_configuration_value(
            frame,
            next_window_configuration_serial(),
            Value::vector(Vec::new()),
        ));
    };
    let Some(fid) = frame.as_frame_id() else {
        return Ok(make_window_configuration_value(
            frame,
            next_window_configuration_serial(),
            Value::vector(Vec::new()),
        ));
    };
    let frame_id = neovm_value::display_vocab::FrameId(fid);
    // Read the Lisp-visible persistent-parameter list before borrowing the
    // managers; the clone step below only allocates markers and runs no Lisp,
    // so the value is the same one GNU reads at snapshot time.
    let persistent_parameters = eval
        .builtin_var_value_by_name("window-persistent-parameters")
        .unwrap_or(Value::NIL);
    let (frames, mut buffers) = eval.frame_manager_read_and_buffer_view_mut();
    if let Some(frame_state) = frames.get(frame_id) {
        let mut snapshot = WindowConfigurationSnapshot {
            frame_id,
            change_stamp: frame_state.change_stamp,
            tree:
                crate::window::window_markers::clone_window_tree_with_independent_position_markers(
                    &mut buffers,
                    frame_state.tree(),
                ),
            selected_window: frame_state.selected_window,
            current_buffer: buffers.current_buffer_id(),
            minibuffer_window: frame_state.minibuffer_window,
            minibuffer_leaf: frame_state.minibuffer_leaf.as_ref().map(|window| {
                crate::window::window_markers::clone_window_leaf_with_independent_position_markers(
                    &mut buffers,
                    window,
                )
            }),
        };
        normalize_selected_window_point_in_snapshot(&mut snapshot, &mut buffers);
        save_snapshot_persistent_window_parameters(
            &mut snapshot,
            persistent_parameters,
            symbol_mode,
        );
        let roots = window_configuration_snapshot_roots(&snapshot);
        let serial = next_window_configuration_serial();
        crate::emacs_core::builtins::hooks::insert_window_configuration_snapshot(serial, snapshot);
        return Ok(make_window_configuration_value(frame, serial, roots));
    }

    Ok(make_window_configuration_value(
        frame,
        next_window_configuration_serial(),
        Value::vector(Vec::new()),
    ))
}

/// Show SUBSTITUTE in a restored WINDOW whose saved buffer was killed, from
/// its start, with its dedication cleared (`src/window.c:7971-7997`).
fn show_substitute_buffer(
    eval: &mut crate::emacs_core::eval::Context,
    frame_id: neovm_value::display_vocab::FrameId,
    window_id: neovm_edit::emacs_core::display_metrics::WindowId,
    substitute: crate::buffer::BufferId,
) {
    let substitute_point = eval
        .edit
        .buffers
        .get(substitute)
        .map(|buffer| {
            LispCharPos1::from_one_based_usize(buffer.point_char_pos().get().saturating_add(1))
        })
        .unwrap_or(LispCharPos1::ONE);
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let Some(window) = frames
        .get_mut(frame_id)
        .and_then(|frame| frame.find_window_mut(window_id))
    else {
        return;
    };
    if let crate::window::Window::Leaf {
        buffer_id,
        window_start,
        position_markers,
        point,
        old_point,
        dedicated,
        ..
    } = window
    {
        *buffer_id = substitute;
        *window_start = LispCharPos1::ONE;
        *point = substitute_point;
        *old_point = substitute_point;
        *dedicated = Value::NIL;
        *position_markers =
            crate::emacs_core::eval::data::window_state::WindowPositionMarkerState::Detached;
    }
    crate::window::window_markers::attach_window_position_markers(&mut buffers, window);
}

pub(crate) fn builtin_set_window_configuration(
    eval: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("set-window-configuration", &args, 1, 3)?;
    let options = WindowConfigurationRestoreOptions::from_lisp_args(&args);
    set_window_configuration_with_options(eval, args[0], options)
}

pub(crate) fn set_window_configuration_with_options(
    eval: &mut crate::emacs_core::eval::Context,
    configuration: Value,
    options: WindowConfigurationRestoreOptions,
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let Some((_frame, serial)) = window_configuration_parts_from_value(&configuration) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("window-configuration-p"), configuration],
        ));
    };

    let mut focus_redirect_result = Ok(Value::NIL);
    let saved = crate::emacs_core::builtins::hooks::with_window_configuration_snapshot(
        serial,
        WindowConfigurationSnapshot::share,
    );

    'restore: {
        // A configuration whose snapshot is gone restores nothing.
        let Some(saved) = saved else {
            break 'restore;
        };
        // Lisp runs below, and it can evict this configuration from the
        // bounded registry: root the saved state's markers through this copy
        // until the restore ends.  A nonlocal exit leaves the roots to the
        // handler's `unbind_to`, like any specpdl entry.
        let roots = eval.save_specpdl_roots();
        eval.push_specpdl_root({
            let mut saved_roots = Vec::new();
            saved.trace_roots(&mut saved_roots);
            Value::vector(saved_roots)
        });
        // Read the live point BEFORE anything is restored: GNU computes
        // `old_point` at the very top of `Fset_window_configuration`, from the
        // session as it stands (`src/window.c:7692-7733`).
        let prelude = RestorePrelude::read(eval, saved.saved());
        let selected_frame_before_restore =
            eval.frame_manager().selected_frame().map(|frame| frame.id);
        // Then `record-window-buffer` runs for the reused windows
        // (`src/window.c:7754-7769`).  Everything below reads the live
        // windows after that Lisp.
        record_reused_window_buffers(eval, prelude.frame_id, &prelude.saved_leaves)?;
        // Only now copy the saved tree.  GNU installs the saved markers'
        // positions with `set_marker_restricted` after that Lisp, so the
        // copy must see its edits and the narrowing it leaves, not the
        // narrowing in force when the restore began.
        let mut snapshot = {
            let mut buffer_view = eval.buffer_manager_view_mut();
            saved.clone_for_restore(&mut buffer_view)
        };
        let live_current_buffer_point = prelude.live_current_buffer_point;
        // The copy's markers are new objects that only this Rust value holds,
        // and Lisp runs before the tree is installed: root them too.
        eval.push_specpdl_root(window_configuration_snapshot_roots(&snapshot));
        let live_parameters = eval
            .frame_manager()
            .get(snapshot.frame_id)
            .map(collect_frame_window_parameters)
            .unwrap_or_default();
        merge_snapshot_window_parameters(&mut snapshot, &live_parameters, symbol_mode);
        let killed_buffer_policy = KilledBufferWindowPolicy::read(eval);
        // GNU restores the tree only on a live frame (`src/window.c:7743`).
        // On a dead one no window gets a buffer, so none is reported to the
        // function.  It is still called below, with the dead frame and an
        // empty list (8102-8104; FRAME is the saved window's frame, 7738).
        let restore_plan = if eval.frame_manager().get(snapshot.frame_id).is_some() {
            prepare_saved_window_buffer_restoration(eval, &mut snapshot)
        } else {
            SavedWindowRestorePlan::default()
        };
        merge_reused_window_histories(eval, &mut snapshot);
        // GNU conses an entry per killed-buffer window while it walks the saved
        // windows, so its list comes out in reverse walk order.  The list is
        // rooted with the snapshot: Lisp runs before it is passed on.
        let reported_windows = eval.push_specpdl_root_slot(Value::NIL);
        if killed_buffer_policy == KilledBufferWindowPolicy::Report {
            let mut entries = Value::NIL;
            for killed in &restore_plan.killed {
                entries = Value::cons(killed.entry(), entries);
            }
            eval.set_specpdl_root_slot(&reported_windows, entries);
        }
        window_configuration_redisplay::prepare(eval, &mut snapshot, options);
        // GNU fset_redisplay precedes restoring the window tree.
        eval.gnu_mark_frame_redisplay(snapshot.frame_id);
        unshow_frame_root_buffers(eval, snapshot.frame_id);
        if let Some(frame) = eval.frame_manager_mut().get_mut(snapshot.frame_id) {
            // GNU set-window-configuration disconnects/reconnects root-tree
            // leaves through wset_buffer; adjust_window_count invalidates their
            // base_line_pos. A saved tree must never replay an earlier counter.
            snapshot
                .tree
                .for_each_node_mut(|window| window.set_mode_line_base(None));
            // GNU's owned minibuffer is the root's next sibling (frame.c);
            // delete_all_child_windows traverses siblings too. Native storage
            // keeps that owned leaf separately, so clear both possible copies.
            if let Some(live_mini) = frame.minibuffer_leaf.as_mut() {
                live_mini.set_mode_line_base(None);
            }
            if let Some(saved_mini) = snapshot.minibuffer_leaf.as_mut() {
                saved_mini.set_mode_line_base(None);
            }
            frame.set_tree(snapshot.tree);
            // GNU `Fset_window_configuration` does NOT touch
            // `frame->old_selected_window` directly — that field
            // is updated by `window_change_record` from the next
            // `run_window_change_functions` cycle. neomacs's
            // analog is `frame_window_hook_record_from_live_state`.
            frame.selected_window = snapshot.selected_window;
            if options.minibuffer_window == MinibufferWindowRestoration::RestoreSaved {
                frame.minibuffer_window = snapshot.minibuffer_window;
                frame.minibuffer_leaf = snapshot.minibuffer_leaf;
            } else if snapshot
                .minibuffer_leaf
                .as_ref()
                .is_some_and(|mini| frame.minibuffer_window == Some(mini.id()))
            {
                // DONT-SET-MINIWINDOW keeps its live source, not its geometry.
                // `prepare` preserved that source on the restored saved leaf.
                frame.minibuffer_leaf = snapshot.minibuffer_leaf;
            }
        }
        eval.frame_manager_mut().mark_window_topology_changed();
        for &(window_id, buffer_id) in &restore_plan.installs {
            crate::emacs_core::window_cmds::discard_buffers_from_window_history(
                eval.frame_manager_mut(),
                window_id,
                &[Value::make_buffer(buffer_id)],
            )?;
        }
        // GNU `Fset_window_configuration` (`src/window.c:7964-7997`): a window
        // whose saved buffer was killed, and that was not live with a live
        // buffer, gets `other_buffer_safely (Fcurrent_buffer ())` and loses its
        // dedication.  The policy marks it for deletion after geometry
        // reconciliation (8048-8054).
        let mut deletion_candidates = Vec::new();
        let mut substitute_exit: Option<Flow> = None;
        let mut substitute_fallback = None;
        for killed in restore_plan
            .killed
            .iter()
            .filter(|killed| killed.shows == KilledBufferWindowShows::Substitute)
        {
            let substitute = if substitute_exit.is_some() {
                // An earlier window's call exited.  GNU leaves the rest of the
                // tree half restored; Neomacs gives these windows the live
                // fallback too, so none is left on a dead buffer.
                substitute_fallback
            } else {
                let current = eval.edit.buffers.current_buffer_id();
                match crate::emacs_core::buffer_ops::other_buffer_safely(eval, current.as_slice()) {
                    Ok(substitute) => Some(substitute),
                    Err(exit) => {
                        substitute_fallback = exit.live_fallback;
                        substitute_exit = Some(exit.flow);
                        substitute_fallback
                    }
                }
            };
            if let Some(substitute) = substitute {
                show_substitute_buffer(eval, snapshot.frame_id, killed.window, substitute);
            }
            if killed_buffer_policy.deletes(!killed.saved_dedicated.is_nil()) {
                deletion_candidates.push(killed.window);
            }
        }
        if let Some(flow) = substitute_exit {
            return Err(flow);
        }
        // `dead_windows` is consed in walk order and scanned from its head.
        deletion_candidates.reverse();
        // GNU: "Arrange *not* to restore point in the buffer that was current
        // when the window configuration was saved" (`src/window.c:7978-7984`),
        // which it does after installing the saved tree and before selecting
        // the saved window -- so the buffer point derived from that window
        // below sees the live position too.
        live_current_buffer_point.apply(eval, snapshot.frame_id);
        let selected_window_state = eval
            .frame_manager()
            .get(snapshot.frame_id)
            .and_then(|frame| {
                frame
                    .find_window(frame.selected_window)
                    .and_then(|window| match window {
                        crate::window::Window::Leaf {
                            buffer_id, point, ..
                        } => Some((*buffer_id, *point)),
                        crate::window::Window::Internal { .. } => None,
                    })
            });
        if let Some((buffer_id, point)) = selected_window_state
            && let Some(buffer) = eval.edit.buffers.get(buffer_id)
        {
            let byte_pos = buffer.lisp_pos_to_emacs_byte_pos(point);
            let _ = eval
                .edit
                .buffers
                .goto_buffer_emacs_byte_pos(buffer_id, byte_pos);
        }
        if let Some(buffer_id) = snapshot.current_buffer {
            if eval.edit.buffers.get(buffer_id).is_some() {
                eval.set_current_buffer_unrecorded(buffer_id)?;
            } else if let Some((buffer_id, _)) = selected_window_state {
                eval.set_current_buffer_unrecorded(buffer_id)?;
            }
        } else if let Some((buffer_id, _)) = selected_window_state {
            eval.set_current_buffer_unrecorded(buffer_id)?;
        }

        // GNU `Fset_window_configuration` restores the saved tree first, then
        // calls `adjust_frame_size` before returning.  The adjustment matters
        // for the initial batch frame: its saved root may still cover all 24
        // pre-menu-bar rows, while the live frame has a one-line top margin and
        // therefore a 23-line root at row 1.
        window_configuration_geometry::reconcile(eval, snapshot.frame_id)?;
        // GNU adjusts the restored frame's matrices before returning to Lisp
        // (window.c:8043-8045), including the restored owned minibuffer.
        crate::emacs_core::window_cmds::adjust_frame_glyph_matrices(eval, snapshot.frame_id);

        // GNU `Fset_window_configuration` (`src/window.c:8049-8054, 2680-2684`):
        // delete restored dead-buffer windows that `window-deletable-p` allows.
        let deletable_sym = neovm_value::intern::intern("window-deletable-p");
        let delete_window_sym = neovm_value::intern::intern("delete-window");
        if eval.should_invoke_preloaded_lisp(deletable_sym) {
            for wid in deletion_candidates {
                let can_attempt = eval
                    .frame_manager()
                    .get(snapshot.frame_id)
                    .is_some_and(|f| {
                        f.root_window().id() != wid
                            && f.find_window(wid)
                                .is_some_and(crate::window::Window::is_leaf)
                    });
                if !can_attempt {
                    continue;
                }
                let win_val = Value::make_window(wid.0);
                if eval
                    .apply(Value::from_sym_id(deletable_sym), vec![win_val])?
                    .is_truthy()
                {
                    eval.apply(Value::from_sym_id(delete_window_sym), vec![win_val])?;
                }
            }
        }

        eval.gnu_mark_frame_window_change(snapshot.frame_id);
        let frame_to_select = match options.selected_frame {
            SelectedFrameRestoration::RestoreSaved => Some(snapshot.frame_id),
            SelectedFrameRestoration::KeepSelected => selected_frame_before_restore,
        };
        if let Some(frame_id) = frame_to_select {
            let _ = eval.frame_manager_mut().select_frame(frame_id);
        }
        // The restored configuration is accepted; a host that cannot apply
        // its focus redirects must not cancel the redisplay request below.
        focus_redirect_result = crate::emacs_core::frame::sync_gui_frame_focus_redirects(eval);

        // Last, GNU reads the variable again and, if it names a function,
        // calls it under `safe_calln` with the frame, the entries collected
        // above (nil unless it was a function during the walk) and
        // `configuration` (`src/window.c:8102-8104`).
        let restore_function =
            eval.visible_variable_value_or_nil("window-restore-killed-buffer-windows");
        if neovm_eval::emacs_core::builtins::types::value_is_function(eval, restore_function) {
            let entries = eval.specpdl_root_value(&reported_windows);
            eval.safe_funcall(
                restore_function,
                vec![
                    Value::make_frame(snapshot.frame_id.0),
                    entries,
                    Value::symbol("configuration"),
                ],
            )?;
        }
        eval.restore_specpdl_roots(roots);
    }

    // GNU `Fset_window_configuration` marks the frame for redisplay with
    // `fset_redisplay`; it never performs redisplay (or invokes window-change
    // hooks) synchronously.  Besides preserving the public primitive's phase
    // boundary, deferral is essential while `read_minibuf` unwinds: the outer
    // interactive command must get to install its target before the restored
    // caller configuration can be published.  The typed reason crosses both
    // Neomacs gates that correspond to GNU's `windows_or_buffers_changed`:
    // general redisplay and menu preparation.  Window-change hooks remain
    // owned by `redisplay_with_force`, where the live-vs-recorded frame state
    // is compared exactly once per natural redisplay cycle.
    eval.request_menu_bar_rebuild(
        crate::emacs_core::eval::MenuBarRebuildReason::WindowsOrBuffersChanged,
    );
    focus_redirect_result?;
    Ok(Value::T)
}
