//! Native Lisp declarations owned by GNU `src/data.c`'s mirror.

use super::*;
use crate::emacs_core::subr::{FixedMin1, FixedMin2, SubrSpec};

crate::emacs_core::subr::define_subrs! {
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "default-boundp",
        default_boundp_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "default-value",
        default_value_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-default",
        set_default_2,
        FixedMin2::Two,
    )),
}
