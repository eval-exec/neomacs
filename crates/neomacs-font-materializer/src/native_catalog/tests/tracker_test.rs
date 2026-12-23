use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::{CatalogSource, Tracker};
use crate::native_catalog::{FontCatalogChange, FontCatalogChangeCounter, Publication};

/// A process catalog modelled as numbered objects. `stale` stands for
/// changed inputs that the native freshness check would notice.
#[derive(Default)]
struct World {
    object: Cell<u32>,
    stale: Cell<bool>,
    reload_fails: Cell<bool>,
}

impl World {
    /// Another component replaced the current object without telling us.
    fn replace_behind_our_back(&self) {
        self.object.set(self.object.get() + 1);
    }

    fn rebuild(&self) {
        if !self.reload_fails.get() {
            self.object.set(self.object.get() + 1);
            self.stale.set(false);
        }
    }
}

struct FakeSource {
    world: Rc<World>,
    adopted: Rc<RefCell<Vec<u32>>>,
}

impl CatalogSource for FakeSource {
    type Snapshot = u32;

    fn current(&self) -> Option<u32> {
        Some(self.world.object.get())
    }

    fn bring_up_to_date(&mut self) {
        if self.world.stale.get() {
            self.world.rebuild();
        }
    }

    fn reload(&mut self) {
        self.world.rebuild();
    }

    fn adopt(&mut self, snapshot: &u32) {
        self.adopted.borrow_mut().push(*snapshot);
    }
}

struct Fixture {
    world: Rc<World>,
    adopted: Rc<RefCell<Vec<u32>>>,
    changes: FontCatalogChangeCounter,
    tracker: Tracker<FakeSource>,
}

impl Fixture {
    fn new() -> Self {
        let world = Rc::new(World::default());
        let adopted = Rc::new(RefCell::new(Vec::new()));
        let tracker = Tracker::new(FakeSource {
            world: Rc::clone(&world),
            adopted: Rc::clone(&adopted),
        });
        Self {
            world,
            adopted,
            changes: FontCatalogChangeCounter::new(),
            tracker,
        }
    }

    fn publications(&self) -> u64 {
        self.changes.current().get()
    }
}

#[test]
fn a_rescan_of_a_current_catalog_publishes_nothing() {
    let mut fixture = Fixture::new();
    assert_eq!(
        fixture.tracker.rescan(&fixture.changes),
        FontCatalogChange::Unchanged
    );
    assert_eq!(fixture.changes.current(), Publication(0));
}

#[test]
fn a_stale_catalog_is_rebuilt_and_published_once() {
    let mut fixture = Fixture::new();
    fixture.world.stale.set(true);
    assert_eq!(
        fixture.tracker.rescan(&fixture.changes),
        FontCatalogChange::Changed
    );
    assert_eq!(
        fixture.tracker.rescan(&fixture.changes),
        FontCatalogChange::Unchanged
    );
    assert_eq!(fixture.publications(), 1);
}

/// Fontconfig's `FcFontList (NULL, ...)` can rebuild the configuration inside
/// any query. The rebuilt object is current, so a freshness check alone would
/// call it up to date and the change would never be published.
#[test]
fn a_catalog_replaced_by_someone_else_is_published_by_the_next_rescan() {
    let mut fixture = Fixture::new();
    fixture.world.replace_behind_our_back();
    assert_eq!(
        fixture.tracker.rescan(&fixture.changes),
        FontCatalogChange::Changed
    );
    assert_eq!(fixture.tracker.observed(), Some(&1));
    assert_eq!(fixture.publications(), 1);
}

#[test]
fn an_explicit_refresh_publishes_exactly_once() {
    let mut fixture = Fixture::new();
    fixture.tracker.refresh(&fixture.changes);
    assert_eq!(
        fixture.publications(),
        1,
        "a rebuild that replaced the object"
    );

    fixture.world.reload_fails.set(true);
    fixture.tracker.refresh(&fixture.changes);
    assert_eq!(fixture.publications(), 2, "a rebuild that kept the object");

    assert_eq!(
        fixture.tracker.rescan(&fixture.changes),
        FontCatalogChange::Unchanged,
        "a refresh leaves nothing for the next rescan to republish"
    );
}

#[test]
fn every_adopted_baseline_is_handed_to_the_source() {
    let mut fixture = Fixture::new();
    fixture.world.stale.set(true);
    let _ = fixture.tracker.rescan(&fixture.changes);
    fixture.world.replace_behind_our_back();
    let _ = fixture.tracker.rescan(&fixture.changes);
    let _ = fixture.tracker.rescan(&fixture.changes);
    assert_eq!(*fixture.adopted.borrow(), vec![0, 1, 2]);
    assert_eq!(fixture.tracker.source().world.object.get(), 2);
}
