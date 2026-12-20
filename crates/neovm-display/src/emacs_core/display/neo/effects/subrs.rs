//! Native Lisp declarations for renderer effects.

use super::*;
use neovm_eval::emacs_core::subr::{FixedMin1, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::variadic("neomacs--effect-set", set, 1)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-effect-get",
        |ctx, fixed_arg_0| get(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs--effects-apply",
        |ctx, fixed_arg_0| apply(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-effect-schema",
        |ctx, fixed_arg_0| schema(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-effect-names",
        |ctx, fixed_arg_0| names(ctx, &[fixed_arg_0]),
        FixedMin1::Zero,
    )),
}
