//! `SkipBeforeChange` permits are minted only inside `crate::buffer`.
//! `for_skip` is not a public mint.
fn main() {
    let _ = neovm_edit::buffer::ModificationPermit::for_skip;
}
