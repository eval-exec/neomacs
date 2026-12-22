//! GNU Emacs cyclic window ordering and filtering (`next-window`,
//! `previous-window`, `window-list-1`, and `window-list`).
//!
//! Mirrors GNU Emacs 31.1 `src/window.c:2709-3115` (`window_list`,
//! `candidate_window_p`, `decode_next_window_args`, `next_window`,
//! `Fnext_window`, `Fprevious_window`, `window_list_1`, `Fwindow_list`).

use super::{
    AllFramesSymbol, WindowDomain, ensure_selected_frame_id_in_state,
    resolve_window_id_with_pred_in_state, window_value,
};
use crate::window::{DisplayFrameExt, FrameId, FrameManager, WindowId};
use neovm_edit::buffer::{BufferManager, MinibufferDepth};
use neovm_value::error::{EvalResult, LispCondition, signal};
use neovm_value::value::Value;

/// Traversal direction for cyclic window selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WindowCycleDirection {
    Next,
    Previous,
}

/// Decoded `MINIBUF` policy from GNU `decode_next_window_args`
/// (`src/window.c:2836-2844`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MinibufSelection {
    /// `MINIBUF == t`: consider every live minibuffer window.
    All,
    /// `MINIBUF == nil` with an active live minibuffer window on the anchor
    /// window's frame: consider only that specific minibuffer window.
    ActiveOnly(WindowId),
    /// `MINIBUF` is any non-nil non-`t` value, or `MINIBUF == nil` with an
    /// inactive/absent minibuffer: consider no minibuffer windows.
    None,
}

/// Decoded `ALL-FRAMES` scope from GNU `decode_next_window_args`
/// (`src/window.c:2847-2860`) and `candidate_window_p`
/// (`src/window.c:2775-2817`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowFrameFilter {
    /// `ALL-FRAMES == t`: every live frame.
    AllFrames,
    /// `ALL-FRAMES == 'visible`: visible frames on the selected frame's terminal.
    VisibleOnSelectedTerminal { selected_terminal_id: u64 },
    /// `ALL-FRAMES == 0`: visible or iconified frames on the selected frame's
    /// terminal.
    VisibleOrIconifiedOnSelectedTerminal { selected_terminal_id: u64 },
    /// `ALL-FRAMES` is a frame object (live or dead). Preserves the original
    /// Lisp `Value` so cross-frame `next-window` / `previous-window` can signal
    /// `(wrong-type-argument frame-live-p DEAD-FRAME)` with exact identity.
    SpecificFrame { frame_id: FrameId, raw: Value },
    /// `ALL-FRAMES == nil` when the anchor frame has a live minibuffer window
    /// and `minibuf != MinibufSelection::None` (GNU `WINDOWP (all_frames)` arm,
    /// `src/window.c:2806-2814`).
    MinibufferOwnerOrFocusedSharers {
        miniwin_id: WindowId,
        miniwin_frame_id: FrameId,
        miniwin_is_inactive_zero: bool,
    },
    /// `ALL-FRAMES == nil` (without a qualifying minibuffer) or any other
    /// unrecognized non-nil value: anchor window's frame only.
    AnchorFrameOnly(FrameId),
}

/// Fully decoded query shared by `next-window`, `previous-window`,
/// `window-list-1`, and `window-list`.
#[derive(Clone, Copy, Debug)]
struct DecodedWindowCycleQuery {
    anchor_frame_id: FrameId,
    anchor_window_id: WindowId,
    minibuf: MinibufSelection,
    frame_filter: WindowFrameFilter,
}

#[derive(Clone, Copy, Debug)]
struct CanonicalLiveWindow {
    frame_id: FrameId,
    window_id: WindowId,
    is_minibuffer: bool,
}

/// GNU `this_minibuffer_depth (XWINDOW (miniwin)->contents) > 0`
/// (`src/window.c:2837`, `src/minibuf.c:457-470`).
fn minibuffer_window_is_active(
    frames: &FrameManager,
    buffers: &BufferManager,
    innermost_depth: MinibufferDepth,
    miniwin_frame_id: FrameId,
    miniwin_id: WindowId,
) -> bool {
    frames
        .get(miniwin_frame_id)
        .and_then(|frame| frame.find_window(miniwin_id))
        .and_then(|window| window.buffer_id())
        .is_some_and(|buf_id| buffers.active_minibuffer(buf_id, innermost_depth).is_some())
}

/// GNU `is_minibuffer (0, XWINDOW (miniwin)->contents)` (`src/window.c:2814`).
fn minibuffer_window_is_inactive_zero(
    frames: &FrameManager,
    buffers: &BufferManager,
    miniwin_frame_id: FrameId,
    miniwin_id: WindowId,
) -> bool {
    let Some(inactive_zero) = buffers
        .minibuffer_at(MinibufferDepth::INACTIVE)
        .map(|m| m.buffer())
    else {
        return false;
    };
    frames
        .get(miniwin_frame_id)
        .and_then(|frame| frame.find_window(miniwin_id))
        .and_then(|window| window.buffer_id())
        == Some(inactive_zero)
}

impl DecodedWindowCycleQuery {
    /// GNU `decode_next_window_args` (`src/window.c:2827-2861`).
    fn decode(
        frames: &FrameManager,
        buffers: &BufferManager,
        innermost_depth: MinibufferDepth,
        selected_frame_id: FrameId,
        anchor_frame_id: FrameId,
        anchor_window_id: WindowId,
        minibuf_arg: Option<Value>,
        all_frames_arg: Option<Value>,
    ) -> Self {
        let anchor_miniwin = frames
            .get(anchor_frame_id)
            .and_then(|frame| frame.minibuffer_window)
            .and_then(|miniwin_id| {
                frames
                    .find_window_frame_id(miniwin_id)
                    .map(|owner_fid| (owner_fid, miniwin_id))
            });

        let minibuf_val = minibuf_arg.unwrap_or(Value::NIL);
        let minibuf = if minibuf_val == Value::T {
            MinibufSelection::All
        } else if minibuf_val.is_nil() {
            match anchor_miniwin {
                Some((owner_fid, miniwin_id))
                    if minibuffer_window_is_active(
                        frames,
                        buffers,
                        innermost_depth,
                        owner_fid,
                        miniwin_id,
                    ) =>
                {
                    MinibufSelection::ActiveOnly(miniwin_id)
                }
                _ => MinibufSelection::None,
            }
        } else {
            MinibufSelection::None
        };

        let selected_terminal_id = frames
            .get(selected_frame_id)
            .map_or(0, |frame| frame.terminal_id());

        let all_frames_val = all_frames_arg.unwrap_or(Value::NIL);
        let frame_filter = if all_frames_val.is_nil() {
            Self::decode_nil_all_frames(frames, buffers, anchor_frame_id, anchor_miniwin, minibuf)
        } else if all_frames_val == Value::T {
            WindowFrameFilter::AllFrames
        } else if AllFramesSymbol::from_lisp_value(all_frames_val) == Some(AllFramesSymbol::Visible)
        {
            WindowFrameFilter::VisibleOnSelectedTerminal {
                selected_terminal_id,
            }
        } else if all_frames_val.as_fixnum() == Some(0) {
            WindowFrameFilter::VisibleOrIconifiedOnSelectedTerminal {
                selected_terminal_id,
            }
        } else if let Some(raw_id) = all_frames_val.as_frame_id() {
            WindowFrameFilter::SpecificFrame {
                frame_id: FrameId(raw_id),
                raw: all_frames_val,
            }
        } else {
            WindowFrameFilter::AnchorFrameOnly(anchor_frame_id)
        };

        Self {
            anchor_frame_id,
            anchor_window_id,
            minibuf,
            frame_filter,
        }
    }

    fn decode_nil_all_frames(
        frames: &FrameManager,
        buffers: &BufferManager,
        anchor_frame_id: FrameId,
        anchor_miniwin: Option<(FrameId, WindowId)>,
        minibuf: MinibufSelection,
    ) -> WindowFrameFilter {
        if let Some((miniwin_frame_id, miniwin_id)) = anchor_miniwin
            && minibuf != MinibufSelection::None
        {
            WindowFrameFilter::MinibufferOwnerOrFocusedSharers {
                miniwin_id,
                miniwin_frame_id,
                miniwin_is_inactive_zero: minibuffer_window_is_inactive_zero(
                    frames,
                    buffers,
                    miniwin_frame_id,
                    miniwin_id,
                ),
            }
        } else {
            WindowFrameFilter::AnchorFrameOnly(anchor_frame_id)
        }
    }

    /// GNU `candidate_window_p` (`src/window.c:2758-2819`).
    fn matches_candidate(&self, frames: &FrameManager, candidate: CanonicalLiveWindow) -> bool {
        if candidate.is_minibuffer {
            match self.minibuf {
                MinibufSelection::All => {}
                MinibufSelection::ActiveOnly(allowed_mini) => {
                    if candidate.window_id != allowed_mini {
                        return false;
                    }
                }
                MinibufSelection::None => return false,
            }
        }

        let Some(frame) = frames.get(candidate.frame_id) else {
            return false;
        };

        match self.frame_filter {
            WindowFrameFilter::AllFrames => true,
            WindowFrameFilter::AnchorFrameOnly(anchor_fid) => candidate.frame_id == anchor_fid,
            WindowFrameFilter::VisibleOnSelectedTerminal {
                selected_terminal_id,
            } => frame.visibility.is_visible() && frame.terminal_id() == selected_terminal_id,
            WindowFrameFilter::VisibleOrIconifiedOnSelectedTerminal {
                selected_terminal_id,
            } => {
                frame.visibility.is_visible_or_iconified()
                    && frame.terminal_id() == selected_terminal_id
            }
            WindowFrameFilter::SpecificFrame { frame_id, .. } => candidate.frame_id == frame_id,
            WindowFrameFilter::MinibufferOwnerOrFocusedSharers {
                miniwin_id,
                miniwin_frame_id,
                miniwin_is_inactive_zero,
            } => {
                let frame_matches = candidate.frame_id == miniwin_frame_id
                    || (frame.minibuffer_window == Some(miniwin_id)
                        && frame.focus_frame_value().as_frame_id() == Some(miniwin_frame_id.0));
                frame_matches
                    && (self.minibuf == MinibufSelection::All || !miniwin_is_inactive_zero)
            }
        }
    }
}

/// GNU `window_list ()` (`src/window.c:2710-2738`): all live windows across all
/// live frames in `frame-list` order, with each frame's ordinary leaf windows
/// followed by its own live minibuffer leaf (if distinct).
fn canonical_all_live_windows(frames: &FrameManager) -> Vec<CanonicalLiveWindow> {
    let mut windows = Vec::new();
    for frame_id in frames.frame_list() {
        let Some(frame) = frames.get(frame_id) else {
            continue;
        };
        let tree_leaves = frame.window_list();
        for &window_id in &tree_leaves {
            windows.push(CanonicalLiveWindow {
                frame_id,
                window_id,
                is_minibuffer: frame.minibuffer_window == Some(window_id),
            });
        }
        if let Some(mini_leaf) = frame.minibuffer_leaf.as_ref() {
            let mini_id = mini_leaf.id();
            if !tree_leaves.contains(&mini_id) {
                windows.push(CanonicalLiveWindow {
                    frame_id,
                    window_id: mini_id,
                    is_minibuffer: true,
                });
            }
        }
    }
    windows
}

/// Execute GNU `next_window` (`src/window.c:2869-2938`) for either
/// `next-window` or `previous-window`.
pub(super) fn cycle_window(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
    direction: WindowCycleDirection,
) -> EvalResult {
    let innermost_depth = MinibufferDepth::new(eval.minibuffers().depth());
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let selected_fid = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (anchor_fid, anchor_wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;

    let query = DecodedWindowCycleQuery::decode(
        frames,
        &buffers,
        innermost_depth,
        selected_fid,
        anchor_fid,
        anchor_wid,
        args.get(1).copied(),
        args.get(2).copied(),
    );

    // GNU `src/window.c:2879-2881`: if ALL-FRAMES is a frame and WINDOW isn't
    // on that frame, return `(frame-first-window ALL-FRAMES)` (which signals
    // `(wrong-type-argument frame-live-p DEAD-FRAME)` if the frame is dead).
    if let WindowFrameFilter::SpecificFrame { frame_id, raw } = query.frame_filter
        && frame_id != query.anchor_frame_id
    {
        let Some(target_frame) = frames.get(frame_id) else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("frame-live-p"), raw],
            ));
        };
        let first = target_frame
            .window_list()
            .first()
            .copied()
            .unwrap_or(target_frame.selected_window);
        return Ok(window_value(first));
    }

    let all_windows = canonical_all_live_windows(frames);
    let chosen = match direction {
        WindowCycleDirection::Next => {
            if let Some(pos) = all_windows
                .iter()
                .position(|w| w.window_id == query.anchor_window_id)
            {
                all_windows[pos + 1..]
                    .iter()
                    .chain(all_windows[..pos].iter())
                    .find(|&&candidate| query.matches_candidate(frames, candidate))
                    .map(|w| w.window_id)
                    .unwrap_or(query.anchor_window_id)
            } else {
                all_windows
                    .iter()
                    .find(|&&candidate| query.matches_candidate(frames, candidate))
                    .map(|w| w.window_id)
                    .unwrap_or(query.anchor_window_id)
            }
        }
        WindowCycleDirection::Previous => {
            // GNU `src/window.c:2918-2932`: scan forward tracking the last
            // candidate seen; stop upon hitting WINDOW if a preceding candidate
            // was found, otherwise continue to the end to wrap around.
            let mut candidate: Option<WindowId> = None;
            for &entry in &all_windows {
                if entry.window_id == query.anchor_window_id {
                    if candidate.is_some() {
                        break;
                    }
                } else if query.matches_candidate(frames, entry) {
                    candidate = Some(entry.window_id);
                }
            }
            candidate.unwrap_or(query.anchor_window_id)
        }
    };

    Ok(window_value(chosen))
}

/// Execute GNU `window_list_1` (`src/window.c:3024-3053`) for `window-list-1`.
pub(super) fn window_list_1(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let innermost_depth = MinibufferDepth::new(eval.minibuffers().depth());
    let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
    let selected_fid = ensure_selected_frame_id_in_state(frames, &mut buffers);
    let (anchor_fid, anchor_wid) = resolve_window_id_with_pred_in_state(
        frames,
        &mut buffers,
        args.first(),
        WindowDomain::Live,
    )?;

    let query = DecodedWindowCycleQuery::decode(
        frames,
        &buffers,
        innermost_depth,
        selected_fid,
        anchor_fid,
        anchor_wid,
        args.get(1).copied(),
        args.get(2).copied(),
    );

    Ok(collect_rotated_window_list(frames, &query))
}

/// Execute the `window_list_1 (window, minibuf, frame)` tail of GNU
/// `Fwindow_list` (`src/window.c:3075`) after `FRAME` and `WINDOW` validation.
pub(super) fn window_list_for_validated_frame(
    frames: &FrameManager,
    buffers: &BufferManager,
    innermost_depth: MinibufferDepth,
    selected_fid: FrameId,
    frame_id: FrameId,
    start_wid: WindowId,
    minibuf_arg: Option<Value>,
) -> Value {
    let query = DecodedWindowCycleQuery::decode(
        frames,
        buffers,
        innermost_depth,
        selected_fid,
        frame_id,
        start_wid,
        minibuf_arg,
        Some(Value::make_frame(frame_id.0)),
    );
    collect_rotated_window_list(frames, &query)
}

fn collect_rotated_window_list(frames: &FrameManager, query: &DecodedWindowCycleQuery) -> Value {
    let all_windows = canonical_all_live_windows(frames);
    let mut matching: Vec<WindowId> = all_windows
        .into_iter()
        .filter(|&candidate| query.matches_candidate(frames, candidate))
        .map(|w| w.window_id)
        .collect();
    if let Some(start_pos) = matching
        .iter()
        .position(|&wid| wid == query.anchor_window_id)
    {
        matching.rotate_left(start_pos);
    }
    Value::list(matching.into_iter().map(window_value).collect())
}
