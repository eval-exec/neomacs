use neovm_core::tagged::header::{ConsCdrOrNext, ConsCdrWord, ConsWord};
use neovm_core::tagged::value::TaggedValue;

fn bypass(word: &mut ConsWord, cdr: &mut ConsCdrWord, val: TaggedValue) {
    word.store_atomic(val);
    word.set_plain(val);
    cdr.store_atomic(val);
    cdr.set_plain(ConsCdrOrNext { cdr: val });
}

fn main() {}
