//! Targets without a native catalog monitor. Only explicit refreshes, such
//! as Lisp `(clear-font-cache)`, publish changes.

use super::FontCatalogChangeCounter;

pub(crate) struct Monitor {
    changes: &'static FontCatalogChangeCounter,
}

impl Monitor {
    pub(crate) fn start(changes: &'static FontCatalogChangeCounter) -> Self {
        Self { changes }
    }

    pub(crate) fn refresh(&self) {
        self.changes.mark_changed();
    }
}
