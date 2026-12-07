//! Native Lisp declarations for the NS modifier policy.

use super::set_modifier_policy;
use neovm_eval::emacs_core::subr::SubrSpec;

neovm_eval::emacs_core::subr::define_subrs! {
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "neomacs-set-modifier-policy",
        |ctx| set_modifier_policy(ctx, ::std::vec![]),
    )),
}
