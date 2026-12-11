use neovm_core::tagged::header::ConsCell;
use neovm_core::tagged::value::TaggedValue;

unsafe fn bypass(cell: &ConsCell, val: TaggedValue) {
    unsafe {
        cell.set_car(val);
        cell.set_cdr(val);
    }
}

fn main() {}
