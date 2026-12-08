use neovm_core::tagged::gc::with_store_state;
use neovm_core::tagged::mutate::{ConsSlot, ConsWritePermit};
use neovm_core::tagged::value::TaggedValue;

fn escape(cell: TaggedValue) -> ConsWritePermit<'static> {
    with_store_state(|store| {
        unsafe { ConsWritePermit::prepare_in_store_for_test(store, cell, ConsSlot::Car) }.unwrap()
    })
}

fn main() {}
