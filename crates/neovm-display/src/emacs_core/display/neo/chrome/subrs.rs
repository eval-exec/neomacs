//! Native Lisp declarations for renderer chrome controls.

use super::{set_extra_spacing, set_scroll_indicators};
use neovm_eval::emacs_core::subr::{FixedMin1, FixedMin2, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-set-scroll-indicators",
        |ctx, fixed_arg_0| set_scroll_indicators(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "neomacs-set-extra-spacing",
        |ctx, fixed_arg_0, fixed_arg_1| set_extra_spacing(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
}
