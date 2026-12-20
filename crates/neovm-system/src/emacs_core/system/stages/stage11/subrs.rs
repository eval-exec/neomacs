//! W-REG R1 stage 11: core manifest lines 1488-1488 (gnutls-peer-status .. gnutls-peer-status).
//!
//! Crate-private batch: the stage table in `super` owns the public
//! dispatcher and the typed segment id.

use neovm_eval::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    crate_private,
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
            "gnutls-peer-status",
            NativeFn::ContextSlice(crate::emacs_core::process::builtin_gnutls_peer_status),
            SubrArity::new(1, Some(1)),
        )),
}
