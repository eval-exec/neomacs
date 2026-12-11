use neovm_core::tagged::header::{ConsCdrWord, ConsCell, ConsWord};
use neovm_core::tagged::value::TaggedValue;

fn forge() -> ConsCell {
    ConsCell {
        car: ConsWord::new(TaggedValue::NIL),
        cdr_or_next: ConsCdrWord::new(TaggedValue::NIL),
    }
}

fn main() {
    let _ = forge();
}
