use neovm_core::tagged::gc::with_store_state;
use neovm_core::tagged::value::TaggedValue;

fn bypass(cell: TaggedValue, val: TaggedValue) {
    with_store_state(|store| {
        let _ = unsafe {
            neovm_core::tagged::mutate::finish_cons_store_in_store(store, cell, val, false)
        };
    });
}

fn main() {}
