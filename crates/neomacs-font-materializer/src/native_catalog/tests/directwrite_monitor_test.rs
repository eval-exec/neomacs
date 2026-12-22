use std::time::{Duration, Instant};

use super::{DirectWriteSource, Monitor, shared_factory_identity};
use crate::native_catalog::FontCatalogChangeCounter;

/// The monitor and layout's `dwrote` see one system set only because both
/// reach the same shared factory.
#[test]
fn the_shared_directwrite_factory_is_one_process_object() {
    assert_eq!(shared_factory_identity(), shared_factory_identity());
}

#[test]
fn the_system_font_set_offers_an_expiration_event() {
    let changes: &'static FontCatalogChangeCounter =
        Box::leak(Box::new(FontCatalogChangeCounter::new()));
    let monitor = Monitor::start(changes);
    assert!(
        monitor.has_expiration_event(),
        "Windows 10 build 17134 or later exposes IDWriteFontCollection3"
    );
}

#[test]
fn an_explicit_refresh_publishes_once_and_the_monitor_stops_promptly() {
    let changes: &'static FontCatalogChangeCounter =
        Box::leak(Box::new(FontCatalogChangeCounter::new()));
    let monitor = Monitor::start(changes);
    monitor.refresh();
    assert_eq!(changes.current().get(), 1);

    let stopping = Instant::now();
    drop(monitor);
    assert!(stopping.elapsed() < Duration::from_secs(5));
    assert_eq!(changes.current().get(), 1, "stopping publishes nothing");
}

/// `GetSystemFontCollection(TRUE)` swaps the factory's system set for a
/// collection that lists the same faces in another order and has no
/// expiration event. A refresh must keep the font cache service's set, so
/// family-less searches keep their order and the monitor keeps its event.
#[test]
fn a_refresh_keeps_the_system_font_set_and_its_expiration_event() {
    let changes: &'static FontCatalogChangeCounter =
        Box::leak(Box::new(FontCatalogChangeCounter::new()));
    let monitor = Monitor::start(changes);
    let before = monitor.observed_identity();
    assert!(before.is_some(), "the monitor observes the system set");

    monitor.refresh();

    assert_eq!(changes.current().get(), 1, "the refresh publishes once");
    assert_eq!(
        monitor.observed_identity(),
        before,
        "the refresh keeps the system set"
    );
    assert_eq!(
        DirectWriteSource::new()
            .expect("shared DirectWrite factory")
            .system_collection()
            .map(|collection| collection.identity),
        before,
        "the shared factory still answers with the system set"
    );
    assert!(
        monitor.has_expiration_event(),
        "the refreshed set still carries its expiration event"
    );
}
