//! GH #986: a number in a publication's own units cannot become a text-area
//! pixel without the decoder's `from_lisp_payload`; the cross-space
//! conversion belongs to the posn producer alone.
use neovm_eval::emacs_core::eval::data::window_state::FramePx;

fn main() {
    let _y = FramePx::round(14.5).from_text_body();
}
