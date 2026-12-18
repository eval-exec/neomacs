//! GH #986: a window-space payload cannot be read as a frame pixel; the
//! `in_frame_space` door is gone, so a consumer cannot skip the producer's
//! rounding.
use neovm_eval::emacs_core::eval::data::window_state::TextAreaPx;

fn main() {
    let _x = TextAreaPx::from_lisp_payload(5).in_frame_space();
}
