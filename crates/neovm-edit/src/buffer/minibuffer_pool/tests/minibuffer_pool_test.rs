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
