//! The publication rule shared by catalog monitors whose native catalog is
//! an object the process can hold: publish exactly when the current object
//! is replaced.

use super::{FontCatalogChange, FontCatalogChangeCounter};

/// A native catalog that the process sees as one replaceable object.
pub(crate) trait CatalogSource {
    /// An owned reference to one native catalog object. Holding it keeps
    /// that object alive, so its address cannot be reused by a successor,
    /// and two snapshots are equal exactly when they name the same object.
    type Snapshot: PartialEq;

    /// The object the process currently uses, without asking for a rescan.
    fn current(&self) -> Option<Self::Snapshot>;

    /// The native freshness check: rebuild the process catalog if its
    /// inputs changed.
    fn bring_up_to_date(&mut self);

    /// Rebuild the process catalog unconditionally.
    fn reload(&mut self);

    /// Called once for every snapshot the tracker adopts as its baseline,
    /// before any later rescan.
    fn adopt(&mut self, snapshot: &Self::Snapshot) {
        let _ = snapshot;
    }
}

/// Holds the last observed catalog object and publishes its replacements.
pub(crate) struct Tracker<S: CatalogSource> {
    source: S,
    observed: Option<S::Snapshot>,
}

impl<S: CatalogSource> Tracker<S> {
    pub(crate) fn new(mut source: S) -> Self {
        let observed = source.current();
        if let Some(snapshot) = &observed {
            source.adopt(snapshot);
        }
        Self { source, observed }
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn source(&self) -> &S {
        &self.source
    }

    #[cfg(any(windows, test))]
    pub(crate) fn observed(&self) -> Option<&S::Snapshot> {
        self.observed.as_ref()
    }

    /// A scheduled or signalled rescan. Publishes once if the native check
    /// rebuilt the catalog, or if anything else replaced it since the last
    /// observation.
    pub(crate) fn rescan(&mut self, changes: &FontCatalogChangeCounter) -> FontCatalogChange {
        self.source.bring_up_to_date();
        self.sync(changes)
    }

    /// An explicit rebuild. Always exactly one publication, including when
    /// the native rebuild fails or keeps the same object.
    pub(crate) fn refresh(&mut self, changes: &FontCatalogChangeCounter) {
        self.source.reload();
        match self.sync(changes) {
            FontCatalogChange::Changed => {}
            FontCatalogChange::Unchanged => changes.mark_changed(),
        }
    }

    fn sync(&mut self, changes: &FontCatalogChangeCounter) -> FontCatalogChange {
        let current = self.source.current();
        if current == self.observed {
            return FontCatalogChange::Unchanged;
        }
        if let Some(snapshot) = &current {
            self.source.adopt(snapshot);
        }
        self.observed = current;
        changes.mark_changed();
        FontCatalogChange::Changed
    }
}

#[cfg(test)]
#[path = "tests/tracker_test.rs"]
mod tests;
