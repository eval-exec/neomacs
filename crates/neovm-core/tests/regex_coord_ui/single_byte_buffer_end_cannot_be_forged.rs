use neovm_edit::buffer::{EmacsBytePos, SingleByteBufferEnd};

fn main() {
    let _forged = SingleByteBufferEnd(EmacsBytePos::new(10));
}
