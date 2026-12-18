//! GH #986: a Lisp posn payload becomes a `TextAreaPx` only through
//! `from_lisp_payload`, the one place the decoder has established the space.
//! The defining path is named directly; a bare tuple must stay E0423.
use neovm_eval::emacs_core::eval::data::window_state::TextAreaPx;

fn main() {
    let _y = TextAreaPx(5);
}
