use neovm_core::tagged::gc::with_store_state;
use neovm_core::tagged::mutate::{ConsSlot, ConsWritePermit};
use neovm_core::tagged::value::TaggedValue;

fn reuse(cell: TaggedValue, v1: TaggedValue, v2: TaggedValue) {
    with_store_state(|store| {
        if let Ok(permit) = unsafe { ConsWritePermit::prepare_in_store_for_test(store, cell, ConsSlot::Car) } {
            permit.commit_for_test(v1);
            permit.commit_for_test(v2);
        }
    });
}

fn main() {}
