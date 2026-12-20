//! W-REG R1 stage 17: core manifest lines 2110-2159 (time-add .. set-time-zone-rule).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{
    FixedMin1, FixedMin2, FixedMin3, NativeFn, SubrArity, SubrSpec,
};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-add", |_ctx, a0, a1| { let args = &[a0, a1][..]; crate::emacs_core::timefns::builtin_time_add_slice(args) }, FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-subtract", |_ctx, a0, a1| { let args = &[a0, a1][..]; crate::emacs_core::timefns::builtin_time_subtract_slice(args) }, FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-less-p", |_ctx, a0, a1| { let args = &[a0, a1][..]; crate::emacs_core::timefns::builtin_time_less_p_slice(args) }, FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-equal-p", |_ctx, a0, a1| { let args = &[a0, a1][..]; crate::emacs_core::timefns::builtin_time_equal_p_slice(args) }, FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("current-time-string", |_ctx, a0, a1| { let args = &[a0, a1][..]; crate::emacs_core::timefns::builtin_current_time_string_slice(args) }, FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("current-time-zone", |ctx, a0, a1| crate::emacs_core::timefns::builtin_current_time_zone_in_context_slice(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "encode-time",
            NativeFn::ContextSlice(|_ctx, args| crate::emacs_core::timefns::builtin_encode_time_slice(args)),
            SubrArity::new(1, None),
        )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("decode-time", |_ctx, a0, a1, a2| { let args = &[a0, a1, a2][..]; crate::emacs_core::timefns::builtin_decode_time_slice(args) }, FixedMin3::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("time-convert", |ctx, a0, a1| crate::emacs_core::timefns::builtin_time_convert_in_context_slice(ctx, &[a0, a1]), FixedMin2::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("set-time-zone-rule", |_ctx, a0| { let args = &[a0][..]; crate::emacs_core::timefns::builtin_set_time_zone_rule_slice(args) }, FixedMin1::One)),
}
