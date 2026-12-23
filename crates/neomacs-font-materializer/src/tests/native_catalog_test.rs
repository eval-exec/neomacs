use std::cell::Cell;
use std::sync::Arc;

use super::{CatalogSnapshots, FontCatalogChange, FontCatalogChangeCounter};

/// A distinguishable catalog: discovery `n` names its serif family `n`.
fn discovered(n: u32) -> fontdb::Database {
    let mut database = fontdb::Database::new();
    database.set_serif_family(n.to_string());
    database
}

fn serif(database: &fontdb::Database) -> String {
    database.family_name(&fontdb::Family::Serif).to_string()
}

/// Counts discoveries and returns a fresh catalog from each.
struct Discovery(Cell<u32>);

impl Discovery {
    fn new() -> Self {
        Self(Cell::new(0))
    }

    fn run(&self) -> Result<fontdb::Database, ()> {
        self.0.set(self.0.get() + 1);
        Ok(discovered(self.0.get()))
    }

    fn count(&self) -> u32 {
        self.0.get()
    }
}

#[test]
fn a_burst_of_changes_is_one_change_for_every_observer() {
    let counter = FontCatalogChangeCounter::new();
    let mut layout = counter.cursor();
    let mut display_host = counter.cursor();
    counter.mark_changed();
    counter.mark_changed();

    assert_eq!(layout.poll(&counter), FontCatalogChange::Changed);
    assert_eq!(layout.poll(&counter), FontCatalogChange::Unchanged);
    assert_eq!(display_host.poll(&counter), FontCatalogChange::Changed);
    assert_eq!(display_host.poll(&counter), FontCatalogChange::Unchanged);
}

#[test]
fn every_owner_in_one_publication_shares_one_discovery() {
    let changes = FontCatalogChangeCounter::new();
    let snapshots = CatalogSnapshots::new(&changes);
    let discovery = Discovery::new();

    let first = snapshots.database(|| discovery.run()).expect("discovered");
    let second = snapshots.database(|| discovery.run()).expect("shared");
    assert_eq!(discovery.count(), 1);
    assert!(Arc::ptr_eq(&first, &second));
}

#[test]
fn a_published_change_makes_the_next_owner_discover_again() {
    let changes = FontCatalogChangeCounter::new();
    let snapshots = CatalogSnapshots::new(&changes);
    let discovery = Discovery::new();

    let before = snapshots.database(|| discovery.run()).expect("discovered");
    changes.mark_changed();
    let after = snapshots
        .database(|| discovery.run())
        .expect("rediscovered");
    assert_eq!(discovery.count(), 2);
    assert_eq!((serif(&before), serif(&after)), ("1".into(), "2".into()));
    let again = snapshots.database(|| discovery.run()).expect("shared");
    assert_eq!(discovery.count(), 2, "one discovery per publication");
    assert!(Arc::ptr_eq(&after, &again));
}

#[test]
fn a_change_published_during_discovery_is_not_hidden_by_its_result() {
    let changes = FontCatalogChangeCounter::new();
    let snapshots = CatalogSnapshots::new(&changes);
    let discovery = Discovery::new();

    // The native catalog changes while the first discovery is reading it.
    let racing = snapshots
        .database(|| {
            changes.mark_changed();
            discovery.run()
        })
        .expect("discovered");
    let next = snapshots
        .database(|| discovery.run())
        .expect("rediscovered");
    assert_eq!(discovery.count(), 2);
    assert!(!Arc::ptr_eq(&racing, &next));
}

#[test]
fn a_failed_discovery_is_retried_rather_than_kept() {
    let changes = FontCatalogChangeCounter::new();
    let snapshots = CatalogSnapshots::new(&changes);
    let attempts = Cell::new(0);

    let failed = snapshots.database(|| {
        attempts.set(attempts.get() + 1);
        Err::<fontdb::Database, _>("unavailable")
    });
    assert_eq!(failed.err(), Some("unavailable"));
    let recovered = snapshots
        .database(|| {
            attempts.set(attempts.get() + 1);
            Ok::<_, &str>(discovered(7))
        })
        .expect("retried");
    assert_eq!(attempts.get(), 2);
    assert_eq!(serif(&recovered), "7");
}

#[test]
fn concurrent_first_owners_wait_for_one_discovery() {
    let changes = FontCatalogChangeCounter::new();
    let snapshots = CatalogSnapshots::new(&changes);
    let discoveries = std::sync::atomic::AtomicU32::new(0);

    let databases: Vec<Arc<fontdb::Database>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    snapshots
                        .database(|| {
                            discoveries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            std::thread::sleep(std::time::Duration::from_millis(20));
                            Ok::<_, ()>(discovered(1))
                        })
                        .expect("discovered")
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("owner thread"))
            .collect()
    });
    assert_eq!(discoveries.into_inner(), 1);
    assert!(
        databases
            .windows(2)
            .all(|pair| Arc::ptr_eq(&pair[0], &pair[1]))
    );
}

/// A process-lifetime slot, like the real one, for discoveries run on their
/// own thread.
fn leaked_snapshots() -> &'static CatalogSnapshots<'static> {
    let changes: &'static FontCatalogChangeCounter =
        Box::leak(Box::new(FontCatalogChangeCounter::new()));
    Box::leak(Box::new(CatalogSnapshots::new(changes)))
}

#[test]
fn an_owner_adopts_the_discovery_run_ahead_of_it() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let snapshots = leaked_snapshots();
    let discoveries = Arc::new(AtomicU32::new(0));

    let counted = Arc::clone(&discoveries);
    let ahead = super::spawn_discovery_ahead(
        move || snapshots,
        move || Ok::<_, ()>(discovered(counted.fetch_add(1, Ordering::Relaxed) + 1)),
    )
    .expect("discovery thread")
    .join()
    .expect("discovery thread finished")
    .expect("discovered");

    let owner = snapshots
        .database(|| Ok::<_, ()>(discovered(discoveries.fetch_add(1, Ordering::Relaxed) + 1)))
        .expect("shared");
    assert_eq!(discoveries.load(Ordering::Relaxed), 1);
    assert!(Arc::ptr_eq(&ahead, &owner));
    assert_eq!(serif(&owner), "1");
}

#[test]
fn an_owner_arriving_during_the_discovery_ahead_waits_for_it() {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    let snapshots = leaked_snapshots();
    let discoveries = Arc::new(AtomicU32::new(0));
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let counted = Arc::clone(&discoveries);
    let ahead = super::spawn_discovery_ahead(
        move || snapshots,
        move || {
            counted.fetch_add(1, Ordering::Relaxed);
            started_tx.send(()).expect("test waits for the start");
            release_rx.recv().expect("test releases the discovery");
            Ok::<_, ()>(discovered(1))
        },
    )
    .expect("discovery thread");
    started_rx.recv().expect("discovery started");

    // The owner reaches the slot while the discovery ahead holds it.
    let owner_discoveries = Arc::clone(&discoveries);
    let owner = std::thread::spawn(move || {
        snapshots.database(|| {
            owner_discoveries.fetch_add(1, Ordering::Relaxed);
            Ok::<_, ()>(discovered(2))
        })
    });
    std::thread::sleep(std::time::Duration::from_millis(20));
    release_tx.send(()).expect("discovery is waiting");

    let ahead = ahead.join().expect("discovery thread").expect("discovered");
    let owner = owner.join().expect("owner thread").expect("shared");
    assert_eq!(discoveries.load(Ordering::Relaxed), 1);
    assert!(Arc::ptr_eq(&ahead, &owner));
}

#[test]
fn a_failed_discovery_ahead_leaves_the_first_owner_to_retry() {
    let snapshots = leaked_snapshots();
    let ahead = super::spawn_discovery_ahead(
        move || snapshots,
        || Err::<fontdb::Database, _>("unavailable"),
    )
    .expect("discovery thread")
    .join()
    .expect("discovery thread finished");
    assert_eq!(ahead.err(), Some("unavailable"));

    let owner = snapshots
        .database(|| Ok::<_, &str>(discovered(3)))
        .expect("the owner discovers");
    assert_eq!(serif(&owner), "3");
}

/// A catalog of COUNT in-memory faces whose data is not a font.
fn faces(count: usize) -> fontdb::Database {
    let mut database = fontdb::Database::new();
    for n in 0..count {
        database.push_face_info(fontdb::FaceInfo {
            id: fontdb::ID::dummy(),
            source: fontdb::Source::Binary(Arc::new(b"not a font".to_vec())),
            index: 0,
            families: vec![(format!("Face {n}"), fontdb::Language::English_UnitedStates)],
            post_script_name: format!("Face-{n}"),
            style: fontdb::Style::Normal,
            weight: fontdb::Weight::NORMAL,
            stretch: fontdb::Stretch::Normal,
            monospaced: false,
        });
    }
    database
}

#[test]
fn a_read_snapshot_answers_the_weight_axis_of_each_of_its_faces() {
    use cosmic_text::{WeightAxis, WeightAxisLookup};
    let changes = FontCatalogChangeCounter::new();
    let snapshots = CatalogSnapshots::new(&changes);
    let snapshot = snapshots
        .snapshot(|| Ok::<_, ()>(faces(3)))
        .expect("discovered");

    snapshot.weight_axes.sweep(&snapshot.database);
    for face in snapshot.database.faces() {
        assert_eq!(
            snapshot.weight_axes.weight_axis(face.id),
            Some(WeightAxis::Fixed),
            "{}",
            face.post_script_name
        );
    }
    assert_eq!(snapshot.weight_axes.weight_axis(fontdb::ID::dummy()), None);
}

#[test]
fn a_publication_s_owners_share_one_reading_of_its_weight_axes() {
    let changes = FontCatalogChangeCounter::new();
    let snapshots = CatalogSnapshots::new(&changes);

    let first = snapshots
        .snapshot(|| Ok::<_, ()>(faces(1)))
        .expect("discovered");
    let second = snapshots
        .snapshot(|| Ok::<_, ()>(faces(1)))
        .expect("shared");
    assert!(Arc::ptr_eq(&first.database, &second.database));
    assert!(Arc::ptr_eq(&first.weight_axes, &second.weight_axes));

    changes.mark_changed();
    let next = snapshots
        .snapshot(|| Ok::<_, ()>(faces(1)))
        .expect("rediscovered");
    assert!(
        !Arc::ptr_eq(&first.weight_axes, &next.weight_axes),
        "a new catalog has new face ids, so it reads its own axes"
    );
}

#[test]
fn discovery_ahead_returns_before_monitor_initialization_completes() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    let snapshots = leaked_snapshots();
    let monitor_ready = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let ready_in_acquire = Arc::clone(&monitor_ready);
    let ready_in_discover = Arc::clone(&monitor_ready);
    let handle = super::spawn_discovery_ahead(
        move || {
            entered_tx.send(()).expect("worker entered acquire");
            release_rx.recv().expect("test releases monitor init");
            ready_in_acquire.store(true, Ordering::Release);
            snapshots
        },
        move || {
            assert!(
                ready_in_discover.load(Ordering::Acquire),
                "monitor initialization must finish before discovery runs"
            );
            Ok::<_, ()>(discovered(9))
        },
    )
    .expect("spawn discovery ahead");

    // Reaching here proves `spawn_discovery_ahead` returned without waiting
    // for the blocked monitor initialization closure.
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("worker started blocked monitor initialization");
    assert!(!monitor_ready.load(Ordering::Acquire));

    release_tx.send(()).expect("unblock monitor init");
    let database = handle.join().expect("worker finished").expect("discovered");
    assert_eq!(serif(&database), "9");
}
