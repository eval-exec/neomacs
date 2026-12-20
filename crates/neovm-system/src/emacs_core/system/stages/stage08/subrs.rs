//! W-REG R1 stage 08: core manifest lines 1421-1426 (gnutls-asynchronous-parameters .. gnutls-bye).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin2, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("gnutls-asynchronous-parameters", |ctx, a0, a1| crate::emacs_core::process::builtin_gnutls_asynchronous_parameters(ctx, &[a0, a1]), FixedMin2::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("gnutls-bye", |ctx, a0, a1| crate::emacs_core::process::builtin_gnutls_bye_slice(ctx, &[a0, a1]), FixedMin2::Two)),
}
