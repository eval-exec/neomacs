//! Whether a frame may highlight what is under its pointer.
//!
//! GNU's `note_mouse_highlight` (src/xdisp.c) returns early while a menu is
//! open and while the pointer is hidden for typing. Here each of those holds a
//! [`HoverPause`]. The pause ends when its holder is dropped, so a menu cannot
//! be closed in a way that forgets to end it.

use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PointerPresence {
    #[default]
    Outside,
    Inside,
}

/// Keeps a frame from highlighting what is under its pointer.
#[derive(Debug)]
#[must_use = "the pause ends when this is dropped"]
pub(crate) struct HoverPause {
    _pauses: Arc<()>,
}

/// Every pause of one frame holds a clone of the `Arc`.
#[derive(Debug, Default)]
pub(crate) struct HoverPauses(Arc<()>);

impl HoverPauses {
    pub(crate) fn pause(&self) -> HoverPause {
        HoverPause {
            _pauses: Arc::clone(&self.0),
        }
    }

    fn is_paused(&self) -> bool {
        Arc::strong_count(&self.0) > 1
    }
}

#[derive(Debug, Default)]
pub(in crate::render_thread) struct RestingPointer {
    presence: PointerPresence,
    pauses: HoverPauses,
    hidden_for_typing: Option<HoverPause>,
}

impl RestingPointer {
    pub(in crate::render_thread) fn enter(&mut self) {
        self.presence = PointerPresence::Inside;
    }

    pub(in crate::render_thread) fn leave(&mut self) {
        self.presence = PointerPresence::Outside;
    }

    pub(in crate::render_thread) fn is_inside(&self) -> bool {
        self.presence == PointerPresence::Inside
    }

    pub(in crate::render_thread) fn may_hover(&self) -> bool {
        self.is_inside() && !self.pauses.is_paused()
    }

    pub(in crate::render_thread) fn pause_hover(&self) -> HoverPause {
        self.pauses.pause()
    }

    pub(in crate::render_thread) fn set_hidden_for_typing(&mut self, hidden: bool) {
        self.hidden_for_typing = hidden.then(|| self.pause_hover());
    }
}
