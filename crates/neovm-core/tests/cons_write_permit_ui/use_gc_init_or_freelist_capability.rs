use neovm_core::tagged::header::ConsCell;
use neovm_core::tagged::value::TaggedValue;

fn misuse(ptr: *mut ConsCell, val: TaggedValue) {
    let _ = ConsCell::init_fresh_release;
    let _ = ConsCell::init_fresh_plain;
    let _ = ConsCell::link_free_list;
    let _ = (ptr, val);
}

fn main() {}
