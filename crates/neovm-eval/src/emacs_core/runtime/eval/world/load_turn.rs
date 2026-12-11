//! B9 Part 2 (lead #22394): the World turn is the load witness.
//!
//! `load`, `require` and `autoload-do-load` are World-class: their bodies
//! read and push the World-wide `loads_in_progress` and `require_stack`
//! (GNU's `Vloads_in_progress`, lread.c:237, and `require_nesting_list`,
//! fns.c:3768), evaluate a file's forms as top-level forms, and `provide`
//! into `features`. Their bodies take a [`LoadTurn`], and the only way to
//! get one is [`Context::with_load_turn`]. It is meant to run on the thread
//! that holds the World: the Baton holder, the single owner of a Sim World,
//! or a parallel owner holding the serial World under a ticket
//! (`WorldLease::world_held_here`).
//!
//! What the type enforces, and what it does not:
//! - A route into a load body that does not call `with_load_turn` does not
//!   compile. Every load funnels through that one mint, the place Phase 4
//!   turns into the `L_load` acquisition.
//! - The mint is crate-visible, and today it checks the turn only with a
//!   debug assertion. So a new mint site in the wrong place still compiles;
//!   it is caught in debug builds, and by review of the mint sites (the
//!   load and require subrs, the VM-runtime load, `load_file_with_options`,
//!   the loadup bootstrap and `require_value`).
//!
//! The token is zero-sized and carries no runtime state. It is `!Send`, and
//! its brand lifetime is invariant and chosen by `with_load_turn`, so it
//! cannot leave the call that minted it or reach another thread.
//!
//! It proves that the load body was *entered* under the turn, not that the
//! turn is held for the whole body: a ParkWait inside the body (`thread-join`,
//! `mutex-lock`, `condition-wait`, `thread-yield`, a select) gives the World
//! to another thread, as GNU's global lock does. Phase 4 hangs the r7 B9 load
//! lock here: `with_load_turn` acquires the reentrant World lock `L_load`,
//! and every ParkWait under a live token saves its depth, releases it, and
//! restores it on waking. That save/release/restore is deferred to Phase 4
//! (PVM-ARCHITECTURE B9 and §7).

use std::marker::PhantomData;

use crate::emacs_core::eval::Context;

/// Proof that the current load or require body was entered under the World
/// turn. Mint it only with [`Context::with_load_turn`].
#[derive(Clone, Copy, Debug)]
pub struct LoadTurn<'turn> {
    /// Invariant in `'turn`: a token cannot be widened to outlive the
    /// `with_load_turn` call that branded it.
    _brand: PhantomData<fn(&'turn ()) -> &'turn ()>,
    /// The turn belongs to one OS thread.
    _not_send: PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(LoadTurn<'static>: Send, Sync);

impl Context {
    /// Run BODY with a [`LoadTurn`]. The caller holds the World here (see
    /// the module docs); the token BODY receives cannot outlive this call.
    ///
    /// Reentrant: a load body that loads or requires again (a `require` in
    /// the loaded file) mints a nested token here.
    pub(crate) fn with_load_turn<R>(
        &mut self,
        body: impl for<'turn> FnOnce(&mut Context, LoadTurn<'turn>) -> R,
    ) -> R {
        // Same invariant as the World's other Baton-guarded slots
        // (`WorldLease::frontend_seams`). Phase 4 replaces this check with
        // the L_load acquisition.
        debug_assert!(
            self.world_lease().world_held_here(),
            "a load or require body must enter under the World turn"
        );
        body(
            self,
            LoadTurn {
                _brand: PhantomData,
                _not_send: PhantomData,
            },
        )
    }
}
