use super::{MinibufferAcquisition, MinibufferDepth};
use crate::buffer::BufferManager;
use neovm_value::value::Value;

fn depth(n: usize) -> MinibufferDepth {
    MinibufferDepth::new(n)
}

#[test]
fn a_new_slot_installs_and_a_live_slot_is_reused() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let first = buffers.acquire_minibuffer(depth(1));
    let MinibufferAcquisition::Installed(installed) = first else {
        panic!("an empty slot must install a buffer: {first:?}");
    };
    assert_eq!(installed.depth(), depth(1));
    assert_eq!(
        buffers.find_buffer_by_name(" *Minibuf-1*"),
        Some(installed.buffer())
    );
    assert_eq!(
        buffers.acquire_minibuffer(depth(1)),
        MinibufferAcquisition::Reused(installed),
        "a live slot is reused, which is when GNU resets the buffer"
    );
    // Depth 1 was reached without depth 0: the list grows, the gap stays empty.
    assert_eq!(buffers.minibuffer_at(MinibufferDepth::INACTIVE), None);
}

#[test]
fn membership_is_identity_not_name() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let lookalike = buffers.create_buffer(" *Minibuf-7*");
    assert_eq!(
        buffers.pooled_minibuffer(lookalike),
        None,
        "a buffer merely named like a minibuffer is not one"
    );

    let mini = buffers.inactive_minibuffer();
    assert_eq!(mini.depth(), MinibufferDepth::INACTIVE);
    buffers
        .rename_buffer(mini.buffer(), Value::string("renamed"))
        .expect("rename the inactive minibuffer");
    assert_eq!(buffers.pooled_minibuffer(mini.buffer()), Some(mini));
    assert_eq!(
        buffers.inactive_minibuffer(),
        mini,
        "the renamed buffer still serves depth 0"
    );
}

#[test]
fn adoption_by_name_happens_only_for_an_empty_slot() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let existing = buffers.create_buffer(" *Minibuf-2*");
    assert_eq!(
        buffers.acquire_minibuffer(depth(2)).minibuffer().buffer(),
        existing,
        "GNU `Fget_buffer_create` adopts the buffer of that name"
    );
    assert!(buffers.pooled_minibuffer(existing).is_some());
}

#[test]
fn a_killed_slot_keeps_membership_until_it_is_replaced() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let killed = buffers.acquire_minibuffer(depth(1)).minibuffer();
    assert!(buffers.kill_buffer(killed.buffer()));
    // GNU keeps the dead buffer in `Vminibuffer_list`.
    assert_eq!(buffers.pooled_minibuffer(killed.buffer()), Some(killed));
    assert_eq!(buffers.minibuffer_at(depth(1)), Some(killed));

    let replacement = buffers.acquire_minibuffer(depth(1));
    let MinibufferAcquisition::Installed(replacement) = replacement else {
        panic!("a killed slot must not be reused: {replacement:?}");
    };
    assert_ne!(replacement.buffer(), killed.buffer());
    assert_eq!(buffers.pooled_minibuffer(killed.buffer()), None);
    assert_eq!(buffers.minibuffer_at(depth(1)), Some(replacement));
}

#[test]
fn the_inactive_minibuffer_is_taken_without_a_reuse() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let mini = buffers.inactive_minibuffer();
    assert_eq!(buffers.inactive_minibuffer(), mini);
    assert_eq!(
        buffers.acquire_minibuffer(MinibufferDepth::INACTIVE),
        MinibufferAcquisition::Reused(mini)
    );
}

#[test]
fn the_active_depth_is_searched_in_one_to_innermost() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let inactive = buffers.inactive_minibuffer();
    let one = buffers.acquire_minibuffer(depth(1)).minibuffer();
    let two = buffers.acquire_minibuffer(depth(2)).minibuffer();

    assert_eq!(buffers.active_minibuffer(one.buffer(), depth(2)), Some(one));
    assert_eq!(buffers.active_minibuffer(two.buffer(), depth(2)), Some(two));
    assert_eq!(
        buffers.active_minibuffer(two.buffer(), depth(1)),
        None,
        "a depth beyond `minibuf_level` is not active"
    );
    assert_eq!(
        buffers.active_minibuffer(inactive.buffer(), depth(2)),
        None,
        "slot 0 is never an active depth"
    );
    assert!(buffers.is_live_minibuffer(one.buffer(), depth(1)));
    assert!(!buffers.is_live_minibuffer(inactive.buffer(), depth(2)));
}

/// GNU `live_minibuffer_p` rejects the car of `Vminibuffer_list` before it
/// looks at the active slots, while `this_minibuffer_depth` starts at slot 1.
/// A ` *Minibuf-0*` renamed to ` *Minibuf-1*` is adopted for depth 1 too.
#[test]
fn a_buffer_in_slot_zero_and_an_active_slot_is_active_but_not_live() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let inactive = buffers.inactive_minibuffer();
    buffers
        .rename_buffer(inactive.buffer(), Value::string(" *Minibuf-1*"))
        .expect("rename");
    let one = buffers.acquire_minibuffer(depth(1)).minibuffer();
    assert_eq!(one.buffer(), inactive.buffer(), "adopted by name");

    assert_eq!(
        buffers.active_minibuffer(inactive.buffer(), depth(1)),
        Some(one)
    );
    assert!(!buffers.is_live_minibuffer(inactive.buffer(), depth(1)));
}

#[test]
#[should_panic(expected = "already serves minibuffer depth")]
fn a_fixture_cannot_put_one_buffer_at_two_depths() {
    crate::test_utils::init_test_tracing();
    let mut buffers = BufferManager::new();
    let inactive = buffers.inactive_minibuffer();
    let _ = buffers.install_minibuffer_for_test(depth(1), inactive.buffer());
}
