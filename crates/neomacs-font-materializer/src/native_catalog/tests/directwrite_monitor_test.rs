use std::time::{Duration, Instant};

use super::{Monitor, shared_factory_identity};
use crate::native_catalog::FontCatalogChangeCounter;

/// The monitor's update check refreshes layout's `dwrote` view only because
/// both reach the same shared factory.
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
