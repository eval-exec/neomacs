//! GH #986: the producers of the posn pixel spaces compile from outside.
use neovm_eval::emacs_core::eval::data::window_state::{FramePx, TextAreaPx};

fn main() {
    let y = TextAreaPx::from_lisp_payload(5);
    assert_eq!(y.get(), 5);

    let x = FramePx::round(14.5);
    assert_eq!(x.get(), 15);
}
