//! W-REG R1 stage 17: core manifest lines 2110-2159 (time-add .. set-time-zone-rule).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin1, FixedMin2, FixedMin3, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-add", |ctx, a0, a1| { let output = crate::emacs_core::timefns::lisp_time_output_from_context(ctx)?; crate::emacs_core::timefns::builtin_time_add(&[a0, a1], output) }, FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-subtract", |ctx, a0, a1| { let output = crate::emacs_core::timefns::lisp_time_output_from_context(ctx)?; crate::emacs_core::timefns::builtin_time_subtract(&[a0, a1], output) }, FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-less-p", |_ctx, a0, a1| { let args = &[a0, a1][..]; crate::emacs_core::timefns::builtin_time_less_p(args) }, FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-equal-p", |_ctx, a0, a1| { let args = &[a0, a1][..]; crate::emacs_core::timefns::builtin_time_equal_p(args) }, FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("current-time-string", |_ctx, a0, a1| { let args = &[a0, a1][..]; crate::emacs_core::timefns::builtin_current_time_string(args) }, FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("current-time-zone", |ctx, a0, a1| crate::emacs_core::timefns::builtin_current_time_zone_in_context(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::variadic("encode-time", |ctx, args| { let output = crate::emacs_core::timefns::lisp_time_output_from_context(ctx)?; crate::emacs_core::timefns::builtin_encode_time(args, output) }, 1)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("decode-time", |_ctx, a0, a1, a2| { let args = &[a0, a1, a2][..]; crate::emacs_core::timefns::builtin_decode_time(args) }, FixedMin3::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-convert", |ctx, a0, a1| crate::emacs_core::timefns::builtin_time_convert_in_context(ctx, &[a0, a1]), FixedMin2::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("set-time-zone-rule", |_ctx, a0| { let args = &[a0][..]; crate::emacs_core::timefns::builtin_set_time_zone_rule(args) }, FixedMin1::One)),
}
