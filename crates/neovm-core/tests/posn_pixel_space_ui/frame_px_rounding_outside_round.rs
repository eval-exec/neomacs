//! GH #986: a number in a publication's own units becomes a `FramePx` only
//! through `FramePx::round`, which rounds once, at the end. Rounding by hand
//! and building the pixel directly must stay E0423.
use neovm_eval::emacs_core::eval::data::window_state::FramePx;

fn main() {
    let offset = 14.0_f32;
    let _x = FramePx(offset.round() as i64);
}
