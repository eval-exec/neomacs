//! Native Lisp declarations for renderer effects.

use super::*;
use neovm_eval::emacs_core::subr::{FixedMin1, NativeFn, SubrArity, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs--effect-set",
        NativeFn::ContextVec(set),
        SubrArity::new(1, None),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-effect-get",
        |ctx, fixed_arg_0| get(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs--effects-apply",
        |ctx, fixed_arg_0| apply(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-effect-schema",
        |ctx, fixed_arg_0| schema(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-effect-names",
        |ctx, fixed_arg_0| names(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
}
