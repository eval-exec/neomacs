//! `ModificationPermit`'s constructor is private to the buffer module.
//! An external crate cannot name `minted`.
fn main() {
    let _ = neovm_edit::buffer::ModificationPermit::minted;
}
