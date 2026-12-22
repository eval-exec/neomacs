//! The process's native font catalog: one change publication, one snapshot.
//!
//! Discovering the catalog opens every font file the native configuration
//! approves and parses its faces. On a typical Linux desktop that is about
//! 1,700 files and 25-35 ms of startup per discovery. Layout measurement,
//! shaping, the glyph atlas and SVG each own a `fontdb::Database`, and each
//! used to discover the catalog for itself: eight discoveries before the
//! first frame, five of them on the evaluator before `after-init-time`.
//!
//! The catalog is a process resource that only a native change can alter, so
//! it is discovered once per change publication. Platform monitors publish
//! changes to [`NATIVE_CATALOG_CHANGES`]; [`CatalogSnapshots`] keys its
//! snapshot by that counter, and every owner receives a clone of the same
//! discovery. A clone shares the mapped font sources.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontCatalogChange {
    Unchanged,
    Changed,
}

/// Process-wide publication point for native catalog-change events.
///
/// The counter never carries cache-owning pointers across an OS callback. Each
/// font service keeps its own [`FontCatalogChangeCursor`], so one service
/// observing an event cannot consume it before another service sees it. Any
/// number of notifications between two polls still becomes one typed change.
#[derive(Debug, Default)]
pub struct FontCatalogChangeCounter(AtomicU64);

impl FontCatalogChangeCounter {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    pub fn mark_changed(&self) {
        self.0.fetch_add(1, Ordering::Release);
    }

    /// Publication id every service observes. `0` is the counter's initial
    /// value, before any native change has been published.
    #[must_use]
    pub fn current(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn cursor(&self) -> FontCatalogChangeCursor {
        FontCatalogChangeCursor {
            observed: self.0.load(Ordering::Acquire),
        }
    }

    fn publication(&self) -> Publication {
        Publication(self.current())
    }
}

/// Per-consumer position in a process-wide native change counter.
#[derive(Clone, Copy, Debug)]
pub struct FontCatalogChangeCursor {
    observed: u64,
}

impl FontCatalogChangeCursor {
    pub fn poll(&mut self, counter: &FontCatalogChangeCounter) -> FontCatalogChange {
        let current = counter.0.load(Ordering::Acquire);
        if current != self.observed {
            self.observed = current;
            FontCatalogChange::Changed
        } else {
            FontCatalogChange::Unchanged
        }
    }
}

/// The one counter this process's native catalog monitor publishes to. One
/// native backend is compiled per target, so there is exactly one publisher.
pub static NATIVE_CATALOG_CHANGES: FontCatalogChangeCounter = FontCatalogChangeCounter::new();

/// A value of a [`FontCatalogChangeCounter`]: which publication a snapshot
/// was discovered under.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Publication(u64);

enum SnapshotSlot {
    Unbuilt,
    Built {
        publication: Publication,
        database: Arc<fontdb::Database>,
    },
}

/// One discovered catalog per change publication.
///
/// Discovery runs under the slot lock, so concurrent first users wait for one
/// discovery instead of repeating it. The publication is read before
/// discovery starts: a change published while discovery runs labels the
/// result with the older publication, and the next user discovers again.
/// A failed discovery is not stored, so the next user retries.
pub struct CatalogSnapshots<'a> {
    changes: &'a FontCatalogChangeCounter,
    slot: Mutex<SnapshotSlot>,
}

impl<'a> CatalogSnapshots<'a> {
    pub const fn new(changes: &'a FontCatalogChangeCounter) -> Self {
        Self {
            changes,
            slot: Mutex::new(SnapshotSlot::Unbuilt),
        }
    }

    /// The catalog of the current publication, discovering it at most once.
    pub fn database<E>(
        &self,
        discover: impl FnOnce() -> Result<fontdb::Database, E>,
    ) -> Result<Arc<fontdb::Database>, E> {
        let mut slot = self.lock();
        let publication = self.changes.publication();
        match &*slot {
            SnapshotSlot::Built {
                publication: built,
                database,
            } if *built == publication => return Ok(Arc::clone(database)),
            SnapshotSlot::Built { .. } | SnapshotSlot::Unbuilt => {}
        }
        let database = Arc::new(discover()?);
        *slot = SnapshotSlot::Built {
            publication,
            database: Arc::clone(&database),
        };
        Ok(database)
    }

    fn lock(&self) -> MutexGuard<'_, SnapshotSlot> {
        // A panicking discovery stores nothing, so the slot stays coherent.
        self.slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The process's snapshots, keyed by [`NATIVE_CATALOG_CHANGES`].
pub(crate) static SYSTEM_CATALOG: CatalogSnapshots<'static> =
    CatalogSnapshots::new(&NATIVE_CATALOG_CHANGES);

#[cfg(test)]
#[path = "tests/native_catalog_test.rs"]
mod tests;
