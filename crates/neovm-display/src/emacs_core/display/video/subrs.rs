//! Native Lisp declarations for video sessions.

use super::*;
use neovm_eval::emacs_core::subr::{FixedMin1, FixedMin2, FixedMin3, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-video-p",
        |ctx, fixed_arg_0| predicate(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "neomacs-video-load",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| load(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-video-play",
        |ctx, fixed_arg_0| play(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-video-pause",
        |ctx, fixed_arg_0| pause(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-video-stop",
        |ctx, fixed_arg_0| stop(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "neomacs-video-set-loop",
        |ctx, fixed_arg_0, fixed_arg_1| set_loop(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-video-destroy",
        |ctx, fixed_arg_0| destroy(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-video-diagnostics",
        |ctx, fixed_arg_0| diagnostics(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "neomacs-video-begin-measurement-epoch",
        |ctx| begin_measurement_epoch(ctx, ::std::vec![]),
    )),
}
