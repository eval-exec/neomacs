use super::*;

#[test]
fn combined_inotify_masks_keep_gnus_observable_aspect_order() {
    let mask =
        EventMask::ATTRIB | EventMask::CLOSE_WRITE | EventMask::MOVED_FROM | EventMask::ISDIR;
    assert_eq!(
        InotifyBackend::aspects(mask),
        ["isdir", "moved-from", "close-write", "attrib"]
    );
}

#[test]
fn activity_alone_does_not_retire_a_watch_without_control_acknowledgement() {
    let watch_id = WatchId::new(11, 0);
    let activity = WatchActivity::active();
    activity.terminate();
    let mut backend = InotifyBackend {
        worker: None,
        watches: vec![InotifyWatch {
            common: FileWatch {
                id: watch_id.clone(),
                request: InotifyRequest::new(vec!["modify".to_owned()]),
            },
            native_descriptor: 5,
            activity,
        }],
        ids: WatchIdAllocator::default(),
    };

    assert!(!backend.valid_p(&watch_id));
    let batch = backend.drain_events().expect("reconcile native lifecycle");
    assert!(batch.events.is_empty());
    assert!(batch.terminated.is_empty());
    assert!(backend.has_watches());
}

#[test]
fn stale_native_descriptor_event_does_not_target_a_reused_watch() {
    let old_activity = WatchActivity::active();
    old_activity.terminate();
    let new_activity = WatchActivity::active();
    let backend = InotifyBackend {
        worker: None,
        watches: vec![InotifyWatch {
            common: FileWatch {
                id: WatchId::new(12, 0),
                request: InotifyRequest::new(vec!["ignored".to_owned()]),
            },
            native_descriptor: 5,
            activity: new_activity,
        }],
        ids: WatchIdAllocator::default(),
    };

    let translated = backend.translate_event(NativeEvent {
        descriptor: 5,
        activity: Some(old_activity),
        mask: EventMask::IGNORED,
        cookie: 0,
        name: None,
    });

    assert!(translated.is_empty());
}

#[test]
fn inotify_request_keeps_creation_controls_out_of_the_event_filter() {
    let request = InotifyRequest::new(vec![
        "modify".to_owned(),
        "dont-follow".to_owned(),
        "onlydir".to_owned(),
    ]);

    assert!(request.watch_mask.contains(WatchMask::MODIFY));
    assert!(request.watch_mask.contains(WatchMask::DONT_FOLLOW));
    assert!(request.watch_mask.contains(WatchMask::ONLYDIR));
    assert!(request.event_mask.contains(EventMask::MODIFY));
    assert!(!request.event_mask.contains(EventMask::ATTRIB));
}

#[test]
fn overflow_coalescer_preserves_distinct_files_and_unrelated_watches_past_global_cap() {
    let watch_a = WatchId::new(1, 0);
    let watch_b = WatchId::new(2, 0);
    let mut coalescer = OverflowEventCoalescer::new(4);

    // 100 burst events on watch_a/noisy.log must collapse to 1 entry (merging aspects),
    // leaving budget for watch_a/target.txt and an independent budget for watch_b/other.txt.
    for i in 0..100 {
        coalescer.push(InotifyEvent {
            watch_id: watch_a.clone(),
            aspects: if i == 50 {
                vec!["attrib"]
            } else {
                vec!["modify"]
            },
            name: InotifyEventName::Native(PathBuf::from("noisy.log")),
            cookie: 0,
        });
    }
    coalescer.push(InotifyEvent {
        watch_id: watch_a.clone(),
        aspects: vec!["modify"],
        name: InotifyEventName::Native(PathBuf::from("target.txt")),
        cookie: 0,
    });
    // Fill watch_a's remaining per-watch cap (4 total) and confirm extra distinct files on watch_a cap out.
    for i in 0..10 {
        coalescer.push(InotifyEvent {
            watch_id: watch_a.clone(),
            aspects: vec!["create"],
            name: InotifyEventName::Native(PathBuf::from(format!("extra-{i}.tmp"))),
            cookie: 0,
        });
    }
    // Unrelated watch_b still keeps its own independent budget and exact filename.
    coalescer.push(InotifyEvent {
        watch_id: watch_b.clone(),
        aspects: vec!["modify"],
        name: InotifyEventName::Native(PathBuf::from("important.txt")),
        cookie: 0,
    });

    let events = coalescer.into_events();
    assert_eq!(
        events.len(),
        5,
        "4 distinct files on watch_a + 1 on watch_b"
    );
    assert_eq!(events[0].watch_id, watch_a);
    assert_eq!(
        events[0].name,
        InotifyEventName::Native(PathBuf::from("noisy.log"))
    );
    assert_eq!(events[0].aspects, vec!["modify", "attrib"]);
    assert_eq!(events[1].watch_id, watch_a);
    assert_eq!(
        events[1].name,
        InotifyEventName::Native(PathBuf::from("target.txt"))
    );
    assert_eq!(events[4].watch_id, watch_b);
    assert_eq!(
        events[4].name,
        InotifyEventName::Native(PathBuf::from("important.txt"))
    );
}
