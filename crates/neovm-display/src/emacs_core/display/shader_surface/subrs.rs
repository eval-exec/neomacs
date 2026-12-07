//! Native Lisp declarations for shader surfaces.

use super::*;
use neovm_eval::emacs_core::subr::{
    FixedMin1, FixedMin2, FixedMin3, NativeFn, SubrArity, SubrSpec,
};

neovm_eval::emacs_core::subr::define_subrs! {
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-surface-create",
        NativeFn::ContextVec(create),
        SubrArity::new(0, None),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "neomacs-surface-set-uniform",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| set_uniform(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::Three,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-surface-destroy",
        |ctx, fixed_arg_0| destroy(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "neomacs-surface-available-p",
        |ctx| available(ctx, ::std::vec![]),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "neomacs-frame-shader",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| set_frame_shader(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "neomacs-frame-shader-set-uniform",
        |ctx, fixed_arg_0, fixed_arg_1| set_frame_shader_uniform(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
}
