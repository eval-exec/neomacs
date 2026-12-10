//! Evaluator and Lisp runtime layer shared with `neovm-core`.
//!
//! Extracted from `neovm-core`; the core crate keeps its stable module
//! paths as re-exports.

// The carrier-TLS clear -> install obligation travels as a `#[must_use]`
// proof (`green::carrier_tls::ClearedNativeTables`). A bare statement that
// discards it must be a hard error in every profile, so this deny is part of
// the fence, not a style preference: a cleared table set with no reinstall
// leaves the thread able to run Lisp against empty subr tables (#871 /
// #16441). `let _ = proof;` and `mem::forget(proof)` cannot be lint-denied in
// Rust; those forms are caught at runtime in debug/test builds by the proof's
// Drop, and flagged statically by the carrier-reset tripwire.
#![deny(unused_must_use)]

pub mod emacs_core;
/// One host-cfg classification shared by the registration plan, the H3b
/// bootstrap snapshot and the T6 order gate.
pub mod host_cfg;
/// The build-script-probed activity predicate for [`host_cfg::HostCfgClass`].
///
/// Kept outside `host_cfg` because the source-only generators include that
/// file in `cargo xtask`, which has no build-script probe.
mod host_cfg_active;
pub mod host_effect;
/// The host's GNU reference build surface (X11/NS/W32), derived once and
/// carried by every per-host platform table.
pub(crate) mod platform_surface;

/// Group-1 startup re-home. The bodies stay next to the private items they
/// call. `test_support::authority` is the only public name.
#[cfg(any(test, feature = "test-support"))]
#[path = "emacs_core/runtime/eval/tests/group1_startup_drivers.rs"]
pub(crate) mod group1_startup_drivers;
/// Test support shared by this crate's own unit tests and, behind
/// `test-support`, by core's test build (a dependency crate never has
/// `cfg(test)` on). See TEST-SUPPORT-DESIGN.md rev 2.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(any(test, feature = "test-support"))]
pub mod test_utils;

/// Source-only H3/H3b snapshot generator, shared with
/// `cargo xtask upper-snapshots` and used by the unit-runtime drift test.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../build_support/upper_snapshots.rs"]
pub(crate) mod upper_snapshots_build_support;

// The canonical production registration plan generator is shared with
// `cargo xtask canonical-subr-plan`; eval's cfg(test) plan-consistency test
// calls it so the checked-in TSVs cannot drift from the live sources.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../build_support/canonical_subr_plan.rs"]
pub(crate) mod canonical_subr_plan_build_support;

// The H3 upper-subr source generator is shared with
// `cargo xtask upper-subrs`; eval's cfg(test) drift test renders the tracked
// source from the H3 ledger so a hand edit or a stale ledger cannot land.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../build_support/upper_subrs_generated.rs"]
pub(crate) mod upper_subrs_generated_build_support;

// GNU seeds emacs-version from configure.ac's PACKAGE_VERSION; version.el
// derives its numeric components from that same value. The evaluator seeds
// the bare variable, so the constants live here (stage-4 W5/E13); the core
// crate keeps the historical crate-root paths as re-exports.
macro_rules! gnu_emacs_version {
    ($major:literal, $minor:literal $(, $micro:literal)?) => {
        /// The GNU Emacs version whose Lisp tree and compatibility surface we track.
        pub const GNU_EMACS_VERSION: &str =
            concat!(stringify!($major), ".", stringify!($minor) $(, ".", stringify!($micro))?);
        #[doc(hidden)]
        pub const GNU_EMACS_MAJOR_VERSION: u32 = $major;
        #[doc(hidden)]
        pub const GNU_EMACS_MINOR_VERSION: u32 = $minor;
        $(const _: u32 = $micro;)?
    };
}

gnu_emacs_version!(31, 1);

/// Contract-fixture names for the dormant era loan. The items stay
/// `#[doc(hidden)]` on the value side, which is the cross-crate surface a
/// `pub(crate)` item cannot cross. Production code does not use this path.
#[cfg(feature = "contract-fixtures")]
#[doc(hidden)]
pub use neovm_value::tagged::gc::{EraWorldLoan, SymbolRootDesignators, WorldIdentity, WorldLoan};

/// Contract-fixture names for the dormant keeper typestates. Production
/// builds keep the module crate-private. The items stay `#[doc(hidden)]`.
#[cfg(feature = "contract-fixtures")]
#[doc(hidden)]
pub mod pentry_e2_custody {
    pub use crate::emacs_core::eval::parallel_entry::keeper_custody::{
        CustodyFailureNotice, ExportReservation, KeeperCustodyFailure, KeeperReadyRequest,
        RestoredKeeper, ReturnedSerialTicket, StoppedKeeper, SuspendedKeeper,
    };
}

/// Contract-fixture name for the owner-escape root boundary: the trait a
/// ticketed escape's return type must implement so the returned ticket carries
/// its values (`escape_roots_requires_an_impl` holds that it has no fallback).
/// Production builds keep the module crate-private; the item stays
/// `#[doc(hidden)]`.
#[cfg(feature = "contract-fixtures")]
#[doc(hidden)]
pub mod owner_escape_contract {
    pub use crate::emacs_core::eval::parallel_entry::owner_local::EscapeRoots;

    /// Contract-fixture witness proving `Context::parallel_park_in_turn` requires
    /// `H: EscapeRoots + ?Sized` for any Rust-local values held across a park.
    pub fn parallel_park_in_turn_contract<H: EscapeRoots + ?Sized>(
        ctx: &mut crate::emacs_core::eval::Context,
        held: &H,
    ) {
        let _ = ctx.parallel_park_in_turn(
            "contract-fixture",
            crate::emacs_core::eval::parallel_entry::thread_control::ParkWait::Native,
            held,
            None,
        );
    }
}

/// Contract-fixture names for the B9 load witness: a load body takes a
/// `LoadTurn`, and `with_load_turn` is its only mint. Production builds keep
/// these crate-private; the items stay `#[doc(hidden)]`.
#[cfg(feature = "contract-fixtures")]
#[doc(hidden)]
pub mod load_turn_contract {
    use crate::emacs_core::eval::Context;
    pub use crate::emacs_core::eval::world::load_turn::LoadTurn;

    /// The production mint, unchanged.
    pub fn with_load_turn<R>(
        ctx: &mut Context,
        body: impl for<'turn> FnOnce(&mut Context, LoadTurn<'turn>) -> R,
    ) -> R {
        ctx.with_load_turn(body)
    }

    /// The production load body (GNU `Fload` from the `Vloads_in_progress`
    /// check on), called with the turn it requires.
    pub fn load_in_turn(
        ctx: &mut Context,
        turn: LoadTurn<'_>,
        path: &std::path::Path,
    ) -> Result<neovm_value::value::Value, neovm_value::error::EvalError> {
        let name = crate::emacs_core::load::load_path_lisp_string(path);
        crate::emacs_core::load::load_file_with_requested_and_found_options(
            ctx,
            turn,
            path,
            &name,
            &name,
            crate::emacs_core::load::LoadOptions::EXPLICIT,
        )
    }
}

/// Contract-fixture names for the dormant E4-P2 C1 owner-slab lease.
/// Production builds keep these types crate-private; items stay `#[doc(hidden)]`.
#[cfg(feature = "contract-fixtures")]
#[doc(hidden)]
pub mod owner_slab_lease_contract {
    pub use crate::emacs_core::eval::{OwnerSlabHandle, OwnerSlabLease, OwnerSlabLeaseError};
}
