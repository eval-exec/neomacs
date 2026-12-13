//! `AfterPrepare` is the capability `editfns` holds. Its constructor is
//! private, and the type itself is not visible outside `neovm-edit`.
fn main() {
    let _ = neovm_edit::emacs_core::editfns::AfterPrepare::new;
}
