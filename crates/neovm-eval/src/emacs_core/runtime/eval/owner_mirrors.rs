//! What an owner republishes when it runs again (Phase 0 step 2, round 3b).
//!
//! The Context mirrors a few variables in host state (quit and inhibit
//! flags, compiler overrides, the keyboard maps, the GC threshold) and
//! names one Boolean cell in its admission header (`debug-on-next-call`).
//! Each owner write publishes its own effective value at the write. A
//! canonical write by another owner does not reach this Context, so the
//! owner refreshes on its returning continuation, under the baton:
//! [`Context::refresh_owner_mirrors`]. That is also where it drops bindings
//! whose buffer-local storage another owner killed while it was parked, as
//! GNU's thread switch zaps a `SPECPDL_LET_LOCAL` whose local is gone
//! (`src/eval.c:4204-4228`).
//!
//! A buffer's per-buffer slots always hold the effective value of the
//! owner running in it (design §1.3b), so every `BVAR` reader -- redisplay,
//! insertion, undo recording -- stays a slot load. A `let` of a slot the
//! buffer holds binds in place, a `LetLocal` entry as GNU's, and so does
//! `buffer-undo-list`, which is never projected (its storage is the
//! buffer's shared undo state). These bindings swap out when the owner
//! leaves the baton ([`Context::park_owner`]) and back in when it returns,
//! exactly as GNU's thread switch swaps them (`specpdl_unrewind`,
//! `src/eval.c:4134-4234`); while parked, their values sit in the owner's
//! slab. With several owners running at once, the same swap moves to buffer
//! acquire and release.
//!
//! The handoff is typed: [`Context::park_owner`] gives a [`ParkedOwner`],
//! and only [`Context::resume_owner`] takes it back, so an owner cannot
//! run again without its returning continuation. The green-thread runtime
//! (round 3d) calls them at its baton's release and acquire; until then,
//! tests drive them.

use super::owner_bindings::{Channel, UndoTarget};
use super::{Context, SymId, SymbolValueLookup, Value};
use neovm_value::intern::intern;

/// An owner that left the baton: its in-place buffer bindings are swapped
/// out and its host mirrors may be stale. Neither `Copy` nor `Clone`, and
/// only [`Context::resume_owner`] consumes it, so each park has exactly one
/// returning continuation.
#[must_use = "a parked owner runs again only through `Context::resume_owner`"]
#[derive(Debug)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct ParkedOwner {
    /// The obarray generation of the World the owner belongs to.
    generation: u64,
    _thread_confined: std::marker::PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(ParkedOwner: Copy, Clone, Send, Sync);

/// Which way a handoff moves an owner's bindings held in shared storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostBindingSwap {
    /// The owner returns: its bindings go back into shared storage.
    In,
    /// The owner leaves: what its bindings hide goes back.
    Out,
}

/// `debug-on-next-call`, whose `DEFVAR_BOOL` cell the admission header
/// names.
pub(super) fn debug_on_next_call_symbol() -> SymId {
    static SYMBOL: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYMBOL.get_or_init(|| intern("debug-on-next-call"))
}

impl Context {
    /// Swap this owner's parked in-place bindings back in, drop its
    /// bindings whose buffer-local storage is gone, and republish every
    /// host mirror from what it sees now: [`Self::resume_owner`]'s work,
    /// also run alone by tests that simulate another owner's write.
    #[cold]
    #[inline(never)]
    pub(crate) fn refresh_owner_mirrors(&mut self) {
        self.reconcile_aliased_owner_bindings();
        self.swap_host_bindings(HostBindingSwap::In);
        self.retire_dead_owner_locals();
        self.republish_owner_mirrors();
    }

    /// Raw backing value of `quit-flag` for this owner (owner's default slab
    /// binding if any, else canonical raw `LispObjFwd`), without projecting
    /// an unconsumed `QuitRequest` into `self.quit_flag`.
    #[inline]
    pub(crate) fn raw_owner_or_canonical_quit_flag(&self) -> Value {
        if let Some(binding) = self.owner_default_binding(self.quit_flag_symbol) {
            return binding.bound().unwrap_or(Value::NIL);
        }
        self.obarray
            .canonical_value_raw(
                neovm_value::symbol::CanonicalAccess::STORAGE,
                self.quit_flag_symbol,
            )
            .unwrap_or(Value::NIL)
    }

    /// Republish every host mirror ([`super::HostMirror`]) and the debugger
    /// header from what this owner sees now. Allocates nothing, so
    /// admission's commit runs it too. Only the mirrored variables are looked
    /// up: the rest of the runtime projection mask has no mirror to refresh,
    /// and looking up its 83 display and GC variables on every Green resume
    /// was most of a thread switch's cost.
    pub(crate) fn republish_owner_mirrors(&mut self) {
        for mirror in super::HostMirror::ALL {
            self.republish_host_mirror(mirror);
        }
        self.sync_gc_threshold_from_runtime_settings();
        self.point_owner_debugger();
        self.bump_display_var_if_owner_binds_display_var();
    }

    /// Republish MIRROR from the value this owner sees now.
    fn republish_host_mirror(&mut self, mirror: super::HostMirror) {
        let id = self.host_mirror_symbol(mirror);
        let visible = if id == self.quit_flag_symbol {
            self.raw_owner_or_canonical_quit_flag()
        } else {
            match self.find_symbol_value_by_id(id) {
                Ok(SymbolValueLookup::Bound(value)) => value,
                _ => Value::NIL,
            }
        };
        self.sync_cached_runtime_binding_by_id(id, visible);
        self.sync_keyboard_runtime_binding_by_id(id, visible);
    }

    /// The current buffer changed: republish the mirrors of the variables
    /// the buffer left or the buffer entered may hold a local of
    /// (HOST_MIRRORS, from their masks), as GNU's `set_buffer_internal_2`
    /// swaps exactly the bindings found in the old and the new buffer's
    /// `local_var_alist` (src/buffer.c:2374-2391). A switch between two
    /// buffers that hold no mirrored local republishes nothing, whatever
    /// other buffers hold. A mirrored variable that was ever made an alias
    /// has its locals under its target's name, which those masks cannot
    /// attribute, so its bit is added on every switch.
    #[inline]
    pub(crate) fn refresh_host_mirrors_across_switch(
        &mut self,
        host_mirrors: neovm_value::symbol::HostMirrorMask,
    ) {
        let owed = host_mirrors | self.obarray.host_mirror_alias_mask();
        if owed.is_empty() {
            return;
        }
        for index in owed.indices() {
            self.republish_host_mirror(super::HostMirror::ALL[index]);
        }
    }

    /// Each buffer's mask is a superset of the mirrored locals it holds: a
    /// stale-clear bit would leave a mirror showing another buffer's value.
    #[cfg(debug_assertions)]
    pub(crate) fn debug_assert_host_mirror_masks(
        &self,
        previous: Option<neovm_edit::buffer::BufferId>,
        current: neovm_edit::buffer::BufferId,
    ) {
        for id in previous.into_iter().chain(std::iter::once(current)) {
            if let Some(buffer) = self.edit.buffers.get(id) {
                debug_assert!(
                    buffer
                        .host_mirror_mask_counted()
                        .is_subset_of(buffer.host_mirror_mask()),
                    "a buffer's host-mirror mask lost the bit of a local it holds"
                );
            }
        }
    }

    /// Bump `display_var_change_count` when this owner holds any live
    /// slab-resident binding of a display-affecting variable (e.g.
    /// `face-remapping-alist`, `truncate-partial-width-windows`). Parking or
    /// resuming such an owner changes the visible display-variable state while
    /// leaving unrelated thread switches (which hold no display bindings) with
    /// an unchanged epoch.
    fn bump_display_var_if_owner_binds_display_var(&mut self) {
        let has_display_binding = self.owner.slab().is_some_and(|slab| {
            slab.live_records().any(|(_, record)| {
                neovm_edit::buffer::buffer::variable_affects_display_by_sym_id(record.sym)
            })
        });
        if has_display_binding {
            self.display_var_change_count = self.display_var_change_count.wrapping_add(1);
            self.invalidate_display_var_fingerprint_memo();
        }
    }

    /// This owner leaves the baton: its bindings held in shared host
    /// storage swap out, so the next owner sees what they hide (GNU's
    /// `unbind_for_thread_switch`, `src/thread.c:95-99`).
    #[cold]
    #[inline(never)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn park_owner(&mut self) -> ParkedOwner {
        // `lexenv_assq_cache` and `lexenv_special_cache` key on raw cons
        // addresses (`lexenv.bits()`) and store unrooted binding-cell pointers
        // (`command_loop.rs`). While this owner is parked or detached, another
        // thread (Baton worker, parallel-owner serial turn, or stopped era
        // collection) may run GC and recycle those cons addresses. Clear on
        // park so no stale raw-pointer entry sits in a parked Context, and on
        // resume so no stale entry can ever be read after a peer GC.
        self.lexenv_assq_cache.clear();
        self.lexenv_special_cache.clear();
        self.swap_host_bindings(HostBindingSwap::Out);
        self.bump_display_var_if_owner_binds_display_var();
        ParkedOwner {
            generation: self.obarray.generation(),
            _thread_confined: std::marker::PhantomData,
        }
    }

    /// The returning continuation of a PARKED owner, on the thread it runs
    /// on now: the owner's thread state is installed there, the owner's
    /// in-place buffer bindings swap back in, its bindings whose local
    /// another owner killed retire (design §5.4), and every host mirror
    /// shows what it sees again.
    #[cold]
    #[inline(never)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn resume_owner(&mut self, parked: ParkedOwner) {
        debug_assert_eq!(
            parked.generation,
            self.obarray.generation(),
            "an owner resumes in its own World"
        );
        self.lexenv_assq_cache.clear();
        self.lexenv_special_cache.clear();
        self.obarray.refresh_admission();
        self.setup_owner_thread_locals();
        self.refresh_owner_mirrors();
    }

    /// Admitted owners keep the ordinary heap, epoch, cache and table
    /// activation, using borrowed terminal IDs instead of a fresh snapshot.
    #[inline(always)]
    pub(crate) fn setup_owner_thread_locals(&mut self) {
        self.setup_thread_locals_inner::<false>();
    }

    /// Swap each live in-place buffer binding (`LetLocal` entries: a
    /// per-buffer slot's, `buffer-undo-list`'s; `LetDefault` entries of a
    /// per-buffer variable: its default) with the buffer's storage,
    /// GNU's `specpdl_unrewind` on that channel: innermost first going out,
    /// outermost first coming back in. A binding whose buffer or local is
    /// gone turns into a no-op entry, as GNU's does, which drops its parked
    /// value. While the owner is parked its binding values sit in its slab,
    /// which the collector traces from the World (design §1.3b).
    pub(crate) fn swap_host_bindings(&mut self, direction: HostBindingSwap) {
        let mut entries: Vec<usize> = self
            .specpdl
            .iter()
            .enumerate()
            .filter(|(_, entry)| match entry {
                super::SpecBinding::LetLocal { .. } => true,
                super::SpecBinding::LetDefault { sym_id, .. } => self.binds_in_place(*sym_id),
                _ => false,
            })
            .map(|(index, _)| index)
            .collect();
        if entries.is_empty() {
            return;
        }
        if direction == HostBindingSwap::Out {
            entries.reverse();
        }
        for &index in &entries {
            if matches!(
                self.specpdl.get(index),
                Some(super::SpecBinding::LetDefault { .. })
            ) {
                // GNU's thread switch never fails for a value the variable
                // already held.
                let swapped = self.swap_let_binding_for_thread_switch(index);
                debug_assert!(swapped.is_ok(), "a default binding swaps back");
            } else {
                self.swap_local_let_binding_for_thread_switch(index);
            }
        }
        match direction {
            HostBindingSwap::Out => {
                // Each live entry now saves its binding's value.
                let parked: Vec<Value> = entries
                    .iter()
                    .filter_map(|&index| match self.specpdl.get(index) {
                        Some(super::SpecBinding::LetLocal { old_value, .. }) => Some(*old_value),
                        Some(super::SpecBinding::LetDefault { old_value, .. }) => {
                            Some(old_value.as_plain())
                        }
                        _ => None,
                    })
                    .collect();
                self.ensure_owner_slab().park(parked);
            }
            HostBindingSwap::In => {
                if let Some(slab) = self.owner.slab_mut() {
                    slab.unpark();
                }
            }
        }
    }

    /// GNU's thread-switch zap of a `let` whose buffer-local binding is
    /// gone (`src/eval.c:4204-4228`): the record restores nothing at its
    /// pop, and the owner's slot for it goes.
    pub(crate) fn retire_dead_owner_locals(&mut self) {
        let Some(slab) = self.owner.slab() else {
            return;
        };
        let dead: Vec<_> = slab
            .live_records()
            .filter(|(_, record)| {
                matches!(record.channel, Channel::BufferLocal(_))
                    && !matches!(record.undo, UndoTarget::Retired)
                    && self
                        .obarray
                        .thread_projection_of(record.sym)
                        .is_some_and(|projection| {
                            !self.owner_channel_live(record.sym, projection, record.channel)
                        })
            })
            .map(|(id, record)| (id, record.index, record.channel))
            .collect();
        for (id, index, channel) in dead {
            if let Some(slab) = self.owner.slab_mut() {
                slab.replace_undo(id, UndoTarget::Retired);
            }
            self.clear_owner_slot(index, channel);
        }
    }

    /// Name this owner's own `debug-on-next-call` cell in its admission
    /// header while the owner binds the variable's default, and the
    /// canonical cell otherwise.
    #[cold]
    #[inline(never)]
    pub(crate) fn point_owner_debugger(&mut self) {
        let id = debug_on_next_call_symbol();
        let index = self
            .obarray
            .thread_projection_of(id)
            .map(|projection| projection.index());
        let cell = match (index, self.owner.slab_mut()) {
            (Some(index), Some(slab)) if slab.slot(index, Channel::Default).value().is_some() => {
                Some(slab.debugger_cell(index))
            }
            _ => None,
        };
        self.obarray.point_debugger(cell);
    }

    /// The debugger disarmed `debug-on-next-call` through the header's
    /// cell (GNU `debug_on_next_call = 0`, `src/eval.c:298, 338`). When the
    /// cell is this owner's, its binding becomes nil too.
    #[cold]
    #[inline(never)]
    pub(crate) fn owner_debugger_disarmed(&mut self) {
        let id = debug_on_next_call_symbol();
        let Some(index) = self
            .obarray
            .thread_projection_of(id)
            .map(|projection| projection.index())
        else {
            return;
        };
        if let Some(slab) = self.owner.slab_mut()
            && slab.slot(index, Channel::Default).value().is_some()
        {
            slab.set_slot(
                index,
                Channel::Default,
                super::owner_bindings::SlotState::Bound(super::owner_bindings::SlotValue::new(
                    Value::NIL,
                )),
            );
        }
    }
}

#[cfg(test)]
#[path = "tests/owner_mirrors_test.rs"]
mod tests;
