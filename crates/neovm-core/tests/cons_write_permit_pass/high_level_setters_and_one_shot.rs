//! Positive downstream compile contract: valid high-level cons setters and the
//! checked one-shot `store_cons_slot` entry compile cleanly.

use neovm_core::tagged::gc::with_store_state;
use neovm_core::tagged::mutate::{
    ConsJournalPolicy, ConsSlot, classify_compiled_unobserved_cons, set_cons_car, set_cons_cdr,
    store_cons_slot,
};
use neovm_core::tagged::value::TaggedValue;

pub fn check_api_surface() {
    let _high_level: fn(TaggedValue, TaggedValue) -> bool = set_cons_car;
    let _high_level_cdr: fn(TaggedValue, TaggedValue) -> bool = set_cons_cdr;

    fn _exercise(cell: TaggedValue, value: TaggedValue) {
        cell.set_car(value);
        cell.set_cdr(value);
        let _ = with_store_state(|store| {
            let _ = store_cons_slot(store, cell, ConsSlot::Car, value, ConsJournalPolicy::Record);
            let policy = match classify_compiled_unobserved_cons(store, cell) {
                Some(proof) => ConsJournalPolicy::CompiledUnobserved(proof),
                None => ConsJournalPolicy::Record,
            };
            store_cons_slot(store, cell, ConsSlot::Cdr, value, policy)
        });
    }
    let _ = _exercise as fn(TaggedValue, TaggedValue);
}
