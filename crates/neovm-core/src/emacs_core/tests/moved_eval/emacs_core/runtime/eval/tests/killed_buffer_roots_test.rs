//! A killed buffer stays addressable while Lisp holds its object (GNU keeps
//! `buffer-live-p' nil, `buffer-name' nil and `buffer-last-name' for it), and
//! is garbage once nothing does. `garbage-collect' must free the killed
//! buffer's record and its registry entry in that second case.

use crate::emacs_core::eval::Context;
use neovm_value::value::buffer_vocab::BufferId;

/// Create the buffer NAME, kill it, and return its id. Only the id survives
/// on the Rust side, so nothing here roots the buffer object.
fn create_and_kill(ev: &mut Context, name: &str) -> BufferId {
    let id = ev
        .eval_str(&format!("(get-buffer-create {name:?})"))
        .expect("get-buffer-create should evaluate")
        .as_buffer_id()
        .expect("get-buffer-create returns a buffer");
    ev.eval_str(&format!("(kill-buffer {name:?})"))
        .expect("kill-buffer should evaluate");
    id
}

/// Whether the manager still holds a killed-buffer record for ID, and
/// whether the heap's buffer registry still holds its object.
fn retained(ev: &Context, id: BufferId) -> (bool, bool) {
    (
        ev.buffer_manager()
            .dead_buffer_last_name_value(id)
            .is_some(),
        ev.tagged_heap().buffer_value(id).is_some(),
    )
}

#[test]
fn garbage_collect_reclaims_a_killed_buffer_nothing_refers_to() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let id = create_and_kill(&mut ev, "killed-roots-orphan");
    assert_eq!(retained(&ev, id), (true, true));

    ev.eval_str("(garbage-collect)")
        .expect("garbage-collect should evaluate");
    assert_eq!(retained(&ev, id), (false, false));
}

#[test]
fn a_killed_buffer_a_global_holds_keeps_identity_and_last_name_across_garbage_collect() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let held = ev
        .eval_str(
            r#"(progn
                 (setq killed-roots-held (get-buffer-create "killed-roots-held"))
                 (setq killed-roots-list (list killed-roots-held))
                 (kill-buffer killed-roots-held)
                 killed-roots-held)"#,
        )
        .expect("setup should evaluate");
    let id = held.as_buffer_id().expect("a buffer");
    let orphan = create_and_kill(&mut ev, "killed-roots-orphan");

    let result = ev
        .eval_str(
            r#"(progn
                 (garbage-collect)
                 (list (buffer-live-p killed-roots-held)
                       (buffer-name killed-roots-held)
                       (buffer-last-name killed-roots-held)
                       (eq killed-roots-held (car killed-roots-list))
                       (prin1-to-string killed-roots-held)))"#,
        )
        .expect("queries should evaluate");
    assert_eq!(
        crate::emacs_core::print::print_value(&result),
        r##"(nil nil "killed-roots-held" t "#<killed buffer>")"##
    );
    assert_eq!(retained(&ev, id), (true, true));
    assert_eq!(
        ev.tagged_heap().buffer_value(id).map(|value| value.bits()),
        Some(held.bits()),
        "the registry must keep the same object for a buffer Lisp still holds"
    );
    assert_eq!(retained(&ev, orphan), (false, false));
}

#[test]
fn two_thousand_create_and_kill_cycles_leave_no_killed_buffer_records_after_garbage_collect() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    // Suppress automatic GC during the create/kill loop: automatic major GC
    // now reclaims unreferenced killed buffers on its own, while this test
    // isolates explicit `(garbage-collect)` reclaiming all 2000 at once.
    ev.eval_str("(setq gc-cons-threshold most-positive-fixnum)")
        .expect("raise gc-cons-threshold");
    let ids: Vec<BufferId> = (0..2000)
        .map(|i| create_and_kill(&mut ev, &format!("killed-roots-{i}")))
        .collect();
    let count = |ev: &Context| ids.iter().filter(|id| retained(ev, **id).0).count();
    assert_eq!(count(&ev), 2000);

    ev.eval_str("(garbage-collect)")
        .expect("garbage-collect should evaluate");
    assert_eq!(count(&ev), 0);
    assert!(
        ids.iter().all(|id| !retained(&ev, *id).1),
        "no registry entry may outlive its killed buffer"
    );
}

#[test]
fn garbage_collect_keeps_killed_buffers_an_active_buffer_list_cursor_can_reach() {
    // GNU's FOR_EACH_LIVE_BUFFER walk (e.g. unlock_all_files) holds the
    // removed cons of a buffer killed under it, so a collection during the
    // walk cannot free that buffer. The native cursor holds only ids.
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let create = |ev: &mut Context, name: &str| {
        ev.eval_str(&format!("(get-buffer-create {name:?})"))
            .expect("get-buffer-create should evaluate")
            .as_buffer_id()
            .expect("get-buffer-create returns a buffer")
    };
    let a = create(&mut ev, "killed-roots-cursor-a");
    let b = create(&mut ev, "killed-roots-cursor-b");
    let mut cursor = ev.buffer_manager_mut().buffer_list_cursor();
    assert!(cursor.any(|id| id == a));

    ev.eval_str(
        r#"(progn
             (kill-buffer "killed-roots-cursor-a")
             (kill-buffer "killed-roots-cursor-b")
             (garbage-collect))"#,
    )
    .expect("kill and collect should evaluate");
    assert_eq!(retained(&ev, a), (true, true));
    assert_eq!(cursor.next(), Some(b));
    assert_eq!(retained(&ev, b), (true, true));

    drop(cursor);
    ev.eval_str("(garbage-collect)")
        .expect("garbage-collect should evaluate");
    assert_eq!(retained(&ev, a), (false, false));
    assert_eq!(retained(&ev, b), (false, false));
}

#[test]
fn automatic_major_gc_reclaims_unreferenced_killed_buffers_and_keeps_referenced_ones() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    // Bootstrap past the first partition cycle so subsequent cycles run under
    // normal automatic generational + concurrent major pacing.
    ev.eval_str("(setq killed-auto-boot (cons 1 2))")
        .expect("bootstrap root");
    // SAFETY: test owns this Context exclusively on its thread.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        ev.eval_str("(make-list 64 0)").expect("alloc");
        ev.gc_safe_point();
    }

    let held = ev
        .eval_str(
            r#"(progn
                 (setq killed-auto-held (get-buffer-create "killed-auto-held"))
                 (kill-buffer killed-auto-held)
                 killed-auto-held)"#,
        )
        .expect("create and kill held buffer");
    let held_id = held.as_buffer_id().expect("held buffer id");
    let orphan_id = create_and_kill(&mut ev, "killed-auto-orphan");
    let cursor_id = ev
        .eval_str(r#"(get-buffer-create "killed-auto-cursor")"#)
        .expect("cursor buffer")
        .as_buffer_id()
        .expect("cursor buffer id");
    let mut cursor = ev.buffer_manager_mut().buffer_list_cursor();
    assert!(cursor.any(|id| id == cursor_id));
    ev.eval_str(r#"(kill-buffer "killed-auto-cursor")"#)
        .expect("kill cursor buffer");
    assert_eq!(retained(&ev, held_id), (true, true));
    assert_eq!(retained(&ev, orphan_id), (true, true));
    assert_eq!(retained(&ev, cursor_id), (true, true));

    // Drive automatic GC cycles (without calling `garbage-collect`) until a
    // natural major cycle completes (<= major_max_minors + 2 cycles).
    // SAFETY: test owns this Context exclusively on its thread.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1024);
    let mut saw_mid_concurrent = false;
    let mut mid_mark_killed: Option<BufferId> = None;
    let start_gcs = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() < start_gcs + 70 && std::time::Instant::now() < deadline {
        ev.eval_str("(make-list 64 0)").expect("alloc");
        ev.gc_safe_point();
        if ev.tagged_heap().concurrent_mark_running() && !saw_mid_concurrent {
            // Referenced killed buffer must remain fully queryable while the
            // concurrent mark is in flight.
            let mid = ev
                .eval_str(
                    "(list (buffer-live-p killed-auto-held) (buffer-last-name killed-auto-held))",
                )
                .expect("mid-mark query");
            assert_eq!(
                crate::emacs_core::print::print_value(&mid),
                r#"(nil "killed-auto-held")"#
            );
            // A buffer killed mid-mark (after arming) must stay an ordinary
            // root during this in-flight cycle rather than being prematurely
            // reclaimed.
            mid_mark_killed = Some(create_and_kill(&mut ev, "killed-auto-mid-mark"));
            saw_mid_concurrent = true;
        }
        if retained(&ev, orphan_id) == (false, false) && saw_mid_concurrent {
            break;
        }
    }

    assert!(
        saw_mid_concurrent,
        "test must observe an in-flight concurrent major mark"
    );
    let mid_mark_id = mid_mark_killed.expect("mid-mark buffer created");
    assert_eq!(
        retained(&ev, orphan_id),
        (false, false),
        "automatic major GC must reclaim unreferenced killed buffers without manual garbage-collect"
    );
    assert_eq!(
        retained(&ev, mid_mark_id),
        (true, true),
        "a buffer killed after arming must not be prematurely reclaimed by the in-flight mark"
    );
    assert_eq!(
        retained(&ev, held_id),
        (true, true),
        "automatic major GC must keep referenced killed buffers"
    );
    assert_eq!(
        retained(&ev, cursor_id),
        (true, true),
        "automatic major GC must keep killed buffers reachable via an active buffer-list cursor"
    );
    assert!(
        ev.tagged_heap().explicit_ephemeron_arm_is_clear(),
        "automatic major GC settlement must leave heap ephemeron arm clear"
    );
    let after = ev
        .eval_str("(list (buffer-live-p killed-auto-held) (buffer-last-name killed-auto-held))")
        .expect("post-gc query");
    assert_eq!(
        crate::emacs_core::print::print_value(&after),
        r#"(nil "killed-auto-held")"#
    );
    drop(cursor);
    ev.eval_str("(garbage-collect)")
        .expect("explicit garbage-collect after automatic cycle");
    assert_eq!(
        retained(&ev, mid_mark_id),
        (false, false),
        "subsequent GC must reclaim the unreferenced mid-mark killed buffer"
    );
}
