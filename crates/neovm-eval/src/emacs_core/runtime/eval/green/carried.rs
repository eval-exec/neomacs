//! GNU-global state that lives in thread-locals (round 3w, plan-3w.md
//! section 7, C1/C2): the Baton holder's thread-locals hold the World's
//! value, and the World holds it while the holder is parked. A park swaps it
//! out of the parking thread's thread-locals for placeholders; the next
//! resume (or a new thread's start) swaps it back in, on whichever OS thread
//! resumes, and keeps that thread's placeholders for the next park. So a
//! switch moves values and allocates nothing. Sim Worlds never move it, so
//! their thread-local fast paths are unchanged.

use std::any::Any;

/// A piece's placeholder, which the thread-locals hold while the World is
/// elsewhere.
type Placeholder = fn() -> Box<dyn Any>;
/// Exchange a piece with this OS thread's thread-locals.
type Swap = fn(&mut dyn Any);

#[path = "carried/source.rs"]
mod source;
pub(crate) use source::SourceWorldCarriers;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CarrierId {
    Composition,
    Processes,
    Sqlite,
    Dbus,
    Selection,
    Lossage,
    Undo,
    Terminal,
    AllocationCounts,
    Observations,
    PropertyRevision,
    DisplayEpochs,
    TimeZone,
}

/// Every carried piece of World state, with its GNU anchor.
/// This table is the green park list. The source sidecar below names the
/// same callbacks in the same order and does not replace it.
const CARRIERS: &[(Placeholder, Swap)] = &[
    // composite.c `composition_table`.
    (
        neovm_text::emacs_core::composite::world_state_placeholder,
        neovm_text::emacs_core::composite::swap_world_state,
    ),
    // process.c process names (`Vprocess_alist`).
    (
        crate::emacs_core::eval::data::process_state::world_state_placeholder,
        crate::emacs_core::eval::data::process_state::swap_world_state,
    ),
    // sqlite.c connections and statements (Lisp objects, global).
    (
        crate::emacs_core::eval::lifecycle::sqlite_world_state_placeholder,
        crate::emacs_core::eval::lifecycle::sqlite_swap_world_state,
    ),
    // dbusbind.c buses and registered fds.
    (
        crate::emacs_core::eval::lifecycle::dbusbind_world_state_placeholder,
        crate::emacs_core::eval::lifecycle::dbusbind_swap_world_state,
    ),
    // The clipboard, the primary selection and the monitor list.
    (
        crate::emacs_core::builtins::selection_world_state_placeholder,
        crate::emacs_core::builtins::swap_selection_world_state,
    ),
    // keyboard.c `lossage_limit`.
    (
        crate::emacs_core::builtins::symbols::world_state_placeholder,
        crate::emacs_core::builtins::symbols::swap_world_state,
    ),
    // undo.c's compaction latch.
    (
        neovm_edit::emacs_core::undo::world_state_placeholder,
        neovm_edit::emacs_core::undo::swap_world_state,
    ),
    // terminal.c `terminal_list`.
    (
        crate::emacs_core::eval::lifecycle::terminal_world_state_placeholder,
        crate::emacs_core::eval::lifecycle::terminal_swap_world_state,
    ),
    // alloc.c consing counters (`memory-use-counts`).
    (
        neovm_value::value::world_state_placeholder,
        neovm_value::value::swap_world_state,
    ),
    // World-owned collection revision, journal and capture state.
    (
        neovm_value::tagged::collection_reads::world_state_placeholder,
        neovm_value::tagged::collection_reads::swap_world_state,
    ),
    // Property-list write revision (observation).
    (
        neovm_value::symbol::property_revision_world_state_placeholder,
        neovm_value::symbol::swap_property_revision_world_state,
    ),
    // Display-table and window-parameter layout epochs.
    (
        crate::emacs_core::eval::data::window_state::world_state_placeholder,
        crate::emacs_core::eval::data::window_state::swap_world_state,
    ),
    // The time-zone rule (GNU's TZ, process-wide).
    (
        crate::emacs_core::eval::lifecycle::timefns_world_state_placeholder,
        crate::emacs_core::eval::lifecycle::timefns_swap_world_state,
    ),
];

const CARRIER_IDS: [CarrierId; 13] = [
    CarrierId::Composition,
    CarrierId::Processes,
    CarrierId::Sqlite,
    CarrierId::Dbus,
    CarrierId::Selection,
    CarrierId::Lossage,
    CarrierId::Undo,
    CarrierId::Terminal,
    CarrierId::AllocationCounts,
    CarrierId::Observations,
    CarrierId::PropertyRevision,
    CarrierId::DisplayEpochs,
    CarrierId::TimeZone,
];

const fn source_declarations() -> [source::CarrierDeclaration; 13] {
    let mut index = 0;
    let mut declarations = [source::CarrierDeclaration {
        id: CARRIER_IDS[0],
        placeholder: CARRIERS[0].0,
        swap: CARRIERS[0].1,
    }; 13];
    while index < CARRIER_IDS.len() {
        declarations[index] = source::CarrierDeclaration {
            id: CARRIER_IDS[index],
            placeholder: CARRIERS[index].0,
            swap: CARRIERS[index].1,
        };
        index += 1;
    }
    declarations
}

const SOURCE_DECLARATIONS: &[source::CarrierDeclaration] = &source_declarations();

/// The World's thread-local state while its holder is parked, and the
/// placeholders the running holder's thread-locals gave up for it otherwise.
pub(crate) struct CarriedState {
    pieces: Vec<Box<dyn Any>>,
    /// Whether `pieces` holds the World's state (its holder is parked).
    holds_world: bool,
}

impl std::fmt::Debug for CarriedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CarriedState")
            .field("pieces", &self.pieces.len())
            .field("holds_world", &self.holds_world)
            .finish()
    }
}

impl CarriedState {
    /// Placeholders, while the World's state is in the running holder's
    /// thread-locals (when the Green runtime starts).
    #[cold]
    pub(crate) fn placeholders() -> Self {
        Self {
            pieces: CARRIERS
                .iter()
                .map(|(placeholder, _)| placeholder())
                .collect(),
            holds_world: false,
        }
    }

    /// Whether `pieces` holds the World's state. The running holder's
    /// thread-locals hold it when this is false.
    #[cfg(test)]
    pub(super) fn holds_world(&self) -> bool {
        self.holds_world
    }

    /// Take the World's state out of this OS thread's thread-locals.
    #[cold]
    pub(crate) fn stow(&mut self) {
        assert!(
            !self.holds_world,
            "the World's carried state is in two places"
        );
        self.swap();
        self.holds_world = true;
    }

    /// Put the World's state into this OS thread's thread-locals.
    #[cold]
    pub(crate) fn unstow(&mut self) {
        if self.holds_world {
            self.swap();
            self.holds_world = false;
        }
    }

    #[doc(hidden)]
    pub fn swap(&mut self) {
        for ((_, swap), piece) in CARRIERS.iter().zip(&mut self.pieces) {
            swap(&mut **piece);
        }
    }

    /// Swap ONLY the `CarrierId::Observations` slot between this stowed
    /// `CarriedState` and the current OS thread's `collection_reads::STATE`
    /// (`E6-P.4` live-Green era-open / teardown observation-receipt bridge).
    #[cold]
    #[inline(never)]
    pub(crate) fn swap_observations_only(&mut self) {
        let idx = CARRIER_IDS
            .iter()
            .position(|id| matches!(id, CarrierId::Observations))
            .expect("CarrierId::Observations is present in CARRIER_IDS");
        (CARRIERS[idx].1)(&mut *self.pieces[idx]);
    }

    /// Replace the stowed `CarrierId::Observations` piece with a fresh
    /// placeholder, dropping any extra `Rc` clone of the heap's canonical
    /// `ObservationWorld` before `PendingHeapReturn::restore()` verifies
    /// `RefOwners::HeapOnly` (`E6-P.4`).
    #[cold]
    #[inline(never)]
    pub(crate) fn reset_observations_to_placeholder(&mut self) {
        let idx = CARRIER_IDS
            .iter()
            .position(|id| matches!(id, CarrierId::Observations))
            .expect("CarrierId::Observations is present in CARRIER_IDS");
        self.pieces[idx] = (CARRIERS[idx].0)();
    }
}

/// Stash the current OS thread's `CarrierId::Observations` state behind a fresh
/// placeholder (`E6-P.4`, preserving the N13 carried-World-state seal).
#[cold]
#[inline(never)]
pub(crate) fn stash_current_thread_observations() -> Box<dyn Any> {
    let idx = CARRIER_IDS
        .iter()
        .position(|id| matches!(id, CarrierId::Observations))
        .expect("CarrierId::Observations is present in CARRIER_IDS");
    let mut slot = (CARRIERS[idx].0)();
    (CARRIERS[idx].1)(&mut *slot);
    slot
}

/// Restore a previously stashed `CarrierId::Observations` state onto the
/// current OS thread (`E6-P.4`, preserving the N13 carried-World-state seal).
#[cold]
#[inline(never)]
pub(crate) fn restore_current_thread_observations(mut saved: Box<dyn Any>) {
    let idx = CARRIER_IDS
        .iter()
        .position(|id| matches!(id, CarrierId::Observations))
        .expect("CarrierId::Observations is present in CARRIER_IDS");
    (CARRIERS[idx].1)(&mut *saved);
}

/// Replace the current OS thread's `CarrierId::Observations` state with a fresh
/// placeholder and drop the displaced value (`E6-P.4`, preserving the N13 seal)
/// WITHOUT a serial ticket. The displaced value is this thread's clone of the
/// World's `ObservationWorld(Rc<WorldObservations>)`, whose strong count and
/// `observe_scopes` are non-atomic: dropping it while another owner holds the
/// ticket and reattaches (`unstow_serial_world_state -> swap_carried`) is a
/// data race on that block (found by ThreadSanitizer, 2026-12-02). So this
/// is for exactly two situations: an OS thread that never created a Context
/// (its carrier is still the fresh placeholder, nothing World-shared is
/// dropped) and Main's era teardown after every owner has exited. An owner
/// that held a ticket clears through
/// `parallel_entry::serial_park::clear_thread_observations_under_ticket`,
/// which needs the ticket owner as its witness.
#[cold]
#[inline(never)]
pub(crate) fn clear_current_thread_observations_without_ticket() {
    drop(stash_current_thread_observations());
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<(Placeholder, Swap)>() == 16);
    assert!(std::mem::size_of::<CarriedState>() == 32);
};

#[cfg(test)]
mod carriers_round_trip {
    use super::CARRIERS;
    use crate::emacs_core::eval::{Context, ThreadingMode};

    /// Every carrier a green park executes, including one added later.
    /// A panicking stub fails here instead of in the 213-test bucket.
    #[test]
    fn every_carrier_round_trips_in_the_unit_runtime() {
        let _green =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        assert!(!CARRIERS.is_empty());
        for (placeholder, swap) in CARRIERS {
            let mut slot = placeholder();
            swap(&mut *slot);
            swap(&mut *slot);
        }
    }
}

/// Empty carried slots for the unlinked upper layers (peer rulings 5685/5690).
///
/// A park stores the placeholder and a resume swaps it back: the same pair
/// `green/carried.rs` runs for sqlite, dbus, terminal, and timefns.
#[cfg(test)]
mod absent_carried_world_state {
    use std::any::Any;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use crate::emacs_core::eval::lifecycle::{
        dbusbind_swap_world_state, dbusbind_world_state_placeholder,
        live_terminal_ids_in_keyboard_poll_order, sqlite_swap_world_state,
        sqlite_world_state_placeholder, terminal_swap_world_state,
        terminal_world_state_placeholder, timefns_swap_world_state,
        timefns_world_state_placeholder,
    };
    use crate::emacs_core::eval::{Context, ThreadingMode};

    fn green() -> Context {
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime())
    }

    fn panic_text(payload: Box<dyn Any + Send>) -> String {
        match payload.downcast::<String>() {
            Ok(text) => *text,
            Err(payload) => match payload.downcast::<&str>() {
                Ok(text) => (*text).to_owned(),
                Err(_) => "<non-string panic>".to_owned(),
            },
        }
    }

    #[test]
    fn a_green_park_resume_round_trips_the_empty_slots() {
        let _green = green();
        let carriers: [(fn() -> Box<dyn Any>, fn(&mut dyn Any)); 4] = [
            (sqlite_world_state_placeholder, sqlite_swap_world_state),
            (dbusbind_world_state_placeholder, dbusbind_swap_world_state),
            (terminal_world_state_placeholder, terminal_swap_world_state),
            (timefns_world_state_placeholder, timefns_swap_world_state),
        ];
        for (placeholder, swap) in carriers {
            let mut slot = placeholder();
            swap(&mut *slot);
            swap(&mut *slot);
        }
    }

    /// The terminal live-ids slot is an exact premise-asserting unit
    /// implementation, not an absent-layer panic: this runtime holds no
    /// terminal record, so the exact answer is no terminals — GNU's
    /// keyboard.c:8113-8124 zero-live-terminal branch. A terminal record
    /// would make the slot refuse instead; core's registry tests cover the
    /// non-empty answer.
    #[test]
    fn a_terminal_live_ids_slot_answers_exact_empty_in_the_unit_runtime() {
        let _green = green();
        assert!(live_terminal_ids_in_keyboard_poll_order().is_empty());
    }

    #[test]
    fn a_sqlite_subr_still_panics_absent() {
        let mut ctx = green();
        let err = catch_unwind(AssertUnwindSafe(|| {
            let _ = ctx.eval_str("(sqlitep nil)");
        }));
        let text = panic_text(err.expect_err("sqlitep must still panic"));
        assert!(
            text.contains("ABSENT-LAYER system::sqlitep"),
            "sqlite subr panic was {text}"
        );
    }

    #[test]
    fn a_mismatched_slot_panics() {
        let _green = green();
        let swaps: [(fn(&mut dyn Any), &str); 4] = [
            (
                sqlite_swap_world_state,
                "ABSENT-LAYER system::sqlite.world_state_swap (non-empty slot)",
            ),
            (
                dbusbind_swap_world_state,
                "ABSENT-LAYER system::dbusbind.world_state_swap (non-empty slot)",
            ),
            (
                terminal_swap_world_state,
                "ABSENT-LAYER display::terminal.world_state_swap (non-empty slot)",
            ),
            (
                timefns_swap_world_state,
                "ABSENT-LAYER system::timefns.world_state_swap (non-empty slot)",
            ),
        ];
        for (swap, marker) in swaps {
            let err = catch_unwind(AssertUnwindSafe(|| {
                let mut foreign: Box<dyn Any> = Box::new(0x5151_u64);
                swap(&mut *foreign);
            }));
            let text = panic_text(err.expect_err(marker));
            assert!(text.contains(marker), "panic was {text}, wanted {marker}");
        }
    }
}
