//! What a window leaves in its buffer when it stops showing it.
//!
//! GNU `unshow_buffer` (`src/window.c:2500-2545`) runs wherever a window lets
//! go of its buffer: `Fset_window_buffer`, `Fdelete_window_internal`,
//! `delete_all_child_windows`.  It is why a buffer comes back where it was last
//! seen after `C-x 0` or `C-x 1`.  Every such path here goes through this
//! module, before it changes the window.

use crate::window::{FrameId, FrameManager, Window, WindowId};
use neovm_edit::buffer::{BufferManagerMut, LispCharPos1};

/// What happens to the point of the buffer a window lets go of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LeftPoint {
    /// The selected window shows the buffer, so the buffer already holds the
    /// point that matters.
    KeepSelected,
    /// The window that last was selected with this buffer still shows it.
    KeepLastSelected,
    /// The buffer takes the window's point.
    TakeWindow(LispCharPos1),
}

/// Leave WINDOW's start, and maybe its point, in the buffer it shows.  Does
/// nothing for a window that shows no buffer.
pub fn unshow_window_buffer(
    frames: &FrameManager,
    buffers: &mut BufferManagerMut<'_>,
    window: WindowId,
) {
    unshow(frames, buffers, window, &[]);
}

/// Unshow WINDOW after the windows in GONE, which are still in the tree but
/// count as showing nothing.
fn unshow(
    frames: &FrameManager,
    buffers: &mut BufferManagerMut<'_>,
    window: WindowId,
    gone: &[WindowId],
) {
    let Some(&Window::Leaf {
        buffer_id,
        window_start,
        point,
        ..
    }) = frames.lookup_window(window)
    else {
        return;
    };
    let shows_it = |other: WindowId| {
        !gone.contains(&other)
            && frames.lookup_window(other).and_then(Window::buffer_id) == Some(buffer_id)
    };
    let last_selected = buffers
        .get(buffer_id)
        .and_then(|buffer| buffer.last_selected_window());
    let selected = frames.selected_frame().map(|frame| frame.selected_window);

    let left = if selected.is_some_and(shows_it) {
        LeftPoint::KeepSelected
    } else if last_selected.is_some_and(|last| last != window && shows_it(last)) {
        LeftPoint::KeepLastSelected
    } else {
        LeftPoint::TakeWindow(point.max(LispCharPos1::ONE))
    };

    let _ = buffers.set_buffer_last_window_start(buffer_id, window_start);
    match left {
        LeftPoint::KeepSelected | LeftPoint::KeepLastSelected => {}
        LeftPoint::TakeWindow(point) => {
            // `goto` clips to the accessible portion, as GNU does here.
            if let Some(position) = buffers
                .get(buffer_id)
                .map(|buffer| buffer.lisp_pos_to_emacs_byte_pos(point))
            {
                let _ = buffers.goto_buffer_emacs_byte_pos(buffer_id, position);
            }
        }
    }
    if last_selected == Some(window) {
        let _ = buffers.set_buffer_last_selected_window(buffer_id, None);
    }
}

/// [`unshow_window_buffer`] for every leaf under ROOT, except those under KEEP.
///
/// GNU `delete_all_child_windows` (`src/window.c:8126`) visits a window's next
/// sibling before the window.  Of several windows that show one buffer, the
/// first is therefore visited last, and its position is the one that stays.
/// A window already visited shows nothing: once the selected window has gone,
/// it no longer keeps its buffer's point.
pub fn unshow_subtree_buffers(
    frames: &FrameManager,
    buffers: &mut BufferManagerMut<'_>,
    frame: FrameId,
    root: WindowId,
    keep: Option<WindowId>,
) {
    let Some(tree) = frames.get(frame).map(|frame| frame.tree()) else {
        return;
    };
    let kept = keep.map(|keep| tree.leaf_ids_of(keep)).unwrap_or_default();
    let mut leaving = tree.leaf_ids_of(root);
    leaving.retain(|window| !kept.contains(window));
    leaving.reverse();
    for (visited, &window) in leaving.iter().enumerate() {
        unshow(frames, buffers, window, &leaving[..visited]);
    }
}
