use std::marker::PhantomData;

use neovm_edit::buffer::{EmacsBytePos, SingleByteBufferEnd};

fn main() {
    let _forged: SingleByteBufferEnd<'_> =
        SingleByteBufferEnd(EmacsBytePos::new(10), PhantomData);
}
