//! Who gets a key that reaches a native web view.
//!
//! GNU's `keyDown:` for an xwidget (`src/nsxwidget.m:244-278`) reads
//! `isearch-mode` in the current buffer before it asks the page anything:
//! while a search is active every key goes to Emacs.  The AppKit thread
//! cannot read a buffer-local Lisp variable here, so the evaluator publishes
//! the answer with every frame, as it does for [`crate::NsSettings`].

/// The evaluator's answer to "may the page keep keys right now".
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum WebViewKeyPolicy {
    /// Ask the page whether an input element has focus
    /// (`src/nsxwidget.m:262-278`).
    #[default]
    AskPage,
    /// Emacs takes first responder and the key without asking
    /// (`src/nsxwidget.m:246-253`).
    EmacsKeepsKeys,
}

impl WebViewKeyPolicy {
    /// Map the truth value of `isearch-mode` (`src/nsxwidget.m:248`: neither
    /// unbound nor nil).
    #[must_use]
    pub const fn from_isearch_active(active: bool) -> Self {
        if active {
            Self::EmacsKeepsKeys
        } else {
            Self::AskPage
        }
    }
}
