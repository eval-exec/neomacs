//! Native Lisp declarations owned by GNU `src/data.c`'s mirror.

use super::*;
use crate::emacs_core::subr::{FixedMin1, FixedMin2, SubrSpec};

crate::emacs_core::subr::define_subrs! {
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "default-boundp",
        |ctx, fixed_arg_0| default_boundp(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "default-value",
        |ctx, fixed_arg_0| default_value(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-default",
        |ctx, fixed_arg_0, fixed_arg_1| set_default(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
}
