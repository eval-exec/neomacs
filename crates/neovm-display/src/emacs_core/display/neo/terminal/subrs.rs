//! Native Lisp declarations for compositor-owned terminals.

use super::{create, destroy, get_text, resize, set_float, write};
use neovm_eval::emacs_core::subr::{FixedMin1, FixedMin2, FixedMin3, FixedMin4, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "neomacs-terminal-create",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| create(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3]),
        FixedMin4::Three,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "neomacs-terminal-write",
        |ctx, fixed_arg_0, fixed_arg_1| write(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "neomacs-terminal-resize",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| resize(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::Three,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-terminal-destroy",
        |ctx, fixed_arg_0| destroy(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "neomacs-terminal-set-float",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| set_float(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3]),
        FixedMin4::Four,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-terminal-get-text",
        |ctx, fixed_arg_0| get_text(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
}
