//! W-REG R1 stage 09: core manifest lines 1436-1436 (gnutls-deinit .. gnutls-deinit).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{FixedMin1, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("gnutls-deinit", |ctx, a0| crate::emacs_core::process::builtin_gnutls_deinit(ctx, &[a0]), FixedMin1::One)),
}
