//! Routing a thread-projected variable (Phase 0 step 2).
//!
//! Every hot path refuses a projected cell (see `forward::thread_projection`);
//! the slow paths it then reaches recognise it inside their existing
//! per-buffer handling -- on a branch a real per-buffer forwarder never
//! takes, because its slot index is valid -- and come here:
//! - a dynamic binding is the binding owner's (`eval::owner_bindings`);
//! - reads and assignments take the owner's binding first, and the
//!   variable's canonical storage otherwise;
//! - canonical reads with only `&self` compute the logical value from the
//!   canonical storage ([`Context::projected_value`]); every other canonical
//!   operation REVEALS the cell (gives it back its logical arm), runs the
//!   unchanged operation on it, and conceals it again
//!   ([`Context::with_revealed_projection`]). No Lisp runs while a cell is
//!   revealed.
//!
//! Each entry is cold and out of line.

use super::{Context, EvalResult, Flow, LispCondition, SymbolValueLookup, signal};
use neovm_value::forward::{CanonicalArm, LispBufferObjFwd, ThreadProjectionDescriptor};
use neovm_value::intern::SymId;
use neovm_value::symbol::SetInternalBind;
use neovm_value::value::Value;

impl Context {
    /// Hot fast path for reading a thread-projected variable in the current
    /// buffer (all four pillars: `Vm::fast_path_var_ref`,
    /// `Context::builtin_var_value_cached`, `Context::forwarded_buffer_obj_value`,
    /// and `Context::find_symbol_value_by_id`).
    ///
    /// - `CanonicalArm::Plain`: channel is always `Channel::Default`; checks
    ///   `slab.default_slot(index)` without touching `BufferManager`, else
    ///   returns `projection.plain_value()`.
    /// - `CanonicalArm::Forwarded(builtin)` (non-`BufferObj`): channel is
    ///   always `Channel::Default`; checks `slab.default_slot(index)`, else
    ///   reads derived `*-consed` counters (`LispFwdType::Int`) or
    ///   `builtin.descriptor().load()`. `BufferObj` falls back to
    ///   [`Self::projected_value`].
    /// - `CanonicalArm::Localized(blv)`: uses
    ///   [`neovm_value::symbol::Obarray::read_projected_localized_fast`] to
    ///   check the BLV `(alist_epoch, where_buf_id)` cache FIRST (avoiding
    ///   both `with_tagged_heap` and the `local_variable_binding_cell` alist
    ///   walk on cache hits, and skipping `slab.locals` hash lookup when
    ///   `!slab.has_locals()`).
    ///
    /// # Thread Safety
    /// Only the exclusive World Baton holder (Main or a seated/ticketed serial
    /// turn holding `&Context`) may call this method; detached parallel owners
    /// never reach it, so BLV `Cell` reads inside
    /// `read_projected_localized_fast` cannot race any Main BLV swap.
    #[inline(never)]
    pub(crate) fn read_projected_value_fast(
        &self,
        id: SymId,
        projection: &ThreadProjectionDescriptor,
    ) -> SymbolValueLookup {
        self.read_projected_value_fast_with_after_fast_hook(id, projection, || {})
    }

    #[cfg(test)]
    pub(crate) fn read_projected_value_fast_with_after_fast_hook_for_test(
        &self,
        id: SymId,
        projection: &ThreadProjectionDescriptor,
        after_fast: impl FnOnce(),
    ) -> SymbolValueLookup {
        self.read_projected_value_fast_with_after_fast_hook(id, projection, after_fast)
    }

    #[inline(always)]
    fn read_projected_value_fast_with_after_fast_hook(
        &self,
        id: SymId,
        projection: &ThreadProjectionDescriptor,
        after_fast: impl FnOnce(),
    ) -> SymbolValueLookup {
        #[cfg(debug_assertions)]
        let quit_pending_before = self.debug_quit_flag_projected_snapshot(id, projection);
        let (fast, localized_is_local) = self.read_projected_value_fast_inner(id, projection);
        after_fast();
        #[cfg(debug_assertions)]
        self.debug_verify_projected_value_fast(
            id,
            projection,
            fast,
            localized_is_local,
            quit_pending_before,
        );
        let _ = localized_is_local;
        fast
    }

    #[inline]
    fn read_projected_value_fast_inner(
        &self,
        id: SymId,
        projection: &ThreadProjectionDescriptor,
    ) -> (SymbolValueLookup, Option<bool>) {
        match projection.arm() {
            CanonicalArm::Plain => {
                if let Some(slab) = self.owner.slab()
                    && let Some(binding) = slab.default_slot(projection.index()).value()
                {
                    let res = match binding.bound() {
                        Some(value) => {
                            SymbolValueLookup::Bound(projection.project_quit_flag_read(value))
                        }
                        None => SymbolValueLookup::Unbound,
                    };
                    return (res, None);
                }
                let value = projection.plain_value();
                let res = if value.is_unbound() {
                    SymbolValueLookup::Unbound
                } else {
                    SymbolValueLookup::Bound(value)
                };
                (res, None)
            }
            CanonicalArm::Forwarded(builtin) => {
                let fwd = builtin.descriptor();
                if fwd.ty() != neovm_value::forward::LispFwdType::BufferObj {
                    if let Some(slab) = self.owner.slab()
                        && let Some(binding) = slab.default_slot(projection.index()).value()
                    {
                        let res = match binding.bound() {
                            Some(value) => {
                                SymbolValueLookup::Bound(projection.project_quit_flag_read(value))
                            }
                            None => SymbolValueLookup::Unbound,
                        };
                        return (res, None);
                    }
                    if fwd.ty() == neovm_value::forward::LispFwdType::Int
                        && let Some(value) = self.derived_memory_use_read(id)
                    {
                        return (SymbolValueLookup::Bound(value), None);
                    }
                    let res = match fwd.load() {
                        Some(value) if !value.is_unbound() => SymbolValueLookup::Bound(value),
                        _ => SymbolValueLookup::Unbound,
                    };
                    return (res, None);
                }
                (self.projected_value(id, projection), None)
            }
            CanonicalArm::Localized(blv) => {
                let current = self.edit.buffers.current_buffer();
                let (is_local, canonical) =
                    self.obarray.read_projected_localized_fast(id, blv, current);
                if let Some(slab) = self.owner.slab() {
                    let state = if is_local {
                        if let Some(buf) = current {
                            slab.local_slot(projection.index(), buf.id())
                        } else {
                            super::owner_bindings::SlotState::NoBinding
                        }
                    } else {
                        slab.default_slot(projection.index())
                    };
                    if let Some(binding) = state.value() {
                        let res = match binding.bound() {
                            Some(value) => {
                                SymbolValueLookup::Bound(projection.project_quit_flag_read(value))
                            }
                            None => SymbolValueLookup::Unbound,
                        };
                        return (res, Some(is_local));
                    }
                }
                let res = if canonical.is_unbound() {
                    SymbolValueLookup::Unbound
                } else {
                    SymbolValueLookup::Bound(self.project_quit_flag_read(id, canonical))
                };
                (res, Some(is_local))
            }
        }
    }

    #[cfg(debug_assertions)]
    fn debug_quit_flag_projected_snapshot(
        &self,
        id: SymId,
        projection: &ThreadProjectionDescriptor,
    ) -> Option<bool> {
        if !projection.is_quit_flag() && !self.is_quit_flag_symbol(id) {
            return None;
        }
        // Match the exact atomic source consulted by the active arm:
        // - slab bindings and `Forwarded(QuitFlagObj)` read `QUIT_REQUESTED_TLS`
        //   via `owned_pending_for_leaf() != 0`;
        // - `Localized` canonical reads (no slab) read `self.quit_requested.owned_pending() != 0`;
        // - `Plain` canonical reads (no slab) do not apply a quit-flag overlay.
        let has_slab_binding = self.owner.slab().is_some_and(|slab| {
            slab.slot(
                projection.index(),
                super::owner_bindings::access_channel(&self.edit.buffers, id, projection),
            )
            .value()
            .is_some()
        });
        let projected = if has_slab_binding {
            projection.is_quit_flag() && neovm_value::quit::owned_pending_for_leaf() != 0
        } else {
            match projection.arm() {
                CanonicalArm::Plain => false,
                CanonicalArm::Localized(_) => {
                    self.is_quit_flag_symbol(id) && self.quit_requested.owned_pending() != 0
                }
                CanonicalArm::Forwarded(_) => {
                    projection.is_quit_flag() && neovm_value::quit::owned_pending_for_leaf() != 0
                }
            }
        };
        Some(projected)
    }

    /// Slow-path canonical/slab lookup WITHOUT the live `quit-flag` atomic
    /// overlay (`fwd.load_raw()`, raw slab/BLV value). All state read here is
    /// protected by the exclusive World Baton (`&Context`) and cannot change
    /// across `read_projected_value_fast`.
    #[cfg(debug_assertions)]
    fn projected_value_raw_for_debug_verify(
        &self,
        id: SymId,
        projection: &ThreadProjectionDescriptor,
    ) -> SymbolValueLookup {
        if let Some(slab) = self.owner.slab()
            && let Some(binding) = slab
                .slot(
                    projection.index(),
                    super::owner_bindings::access_channel(&self.edit.buffers, id, projection),
                )
                .value()
        {
            return match binding.bound() {
                Some(value) => SymbolValueLookup::Bound(value),
                None => SymbolValueLookup::Unbound,
            };
        }
        let value = match projection.arm() {
            CanonicalArm::Plain => projection.plain_value(),
            CanonicalArm::Localized(blv) => {
                self.obarray
                    .read_projected_localized(id, blv, self.edit.buffers.current_buffer())
            }
            CanonicalArm::Forwarded(builtin) => {
                let fwd = builtin.descriptor();
                if fwd.ty() == neovm_value::forward::LispFwdType::Int
                    && let Some(value) = self.derived_memory_use_read(id)
                {
                    return SymbolValueLookup::Bound(value);
                }
                match fwd.load_raw() {
                    Some(value) => value,
                    None => match fwd.as_buffer_obj_fwd() {
                        Some(buf_fwd) => self.builtin_per_buffer_value(buf_fwd),
                        None => Value::UNBOUND,
                    },
                }
            }
        };
        if value.is_unbound() {
            SymbolValueLookup::Unbound
        } else {
            SymbolValueLookup::Bound(value)
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn debug_verify_projected_value_fast(
        &self,
        id: SymId,
        projection: &ThreadProjectionDescriptor,
        fast: SymbolValueLookup,
        localized_is_local: Option<bool>,
        quit_pending_before: Option<bool>,
    ) {
        if let Some(is_local) = localized_is_local {
            let expected_local = self
                .edit
                .buffers
                .current_buffer()
                .is_some_and(|buf| buf.local_variable_binding_cell(id).is_some());
            debug_assert_eq!(
                is_local,
                expected_local,
                "read_projected_localized_fast channel diverged from buffer local_var_alist for {:?}",
                neovm_value::intern::resolve_sym(id),
            );
        }
        let to_bits = |lookup: SymbolValueLookup| match lookup {
            SymbolValueLookup::Bound(v) => Some(v.bits()),
            SymbolValueLookup::Unbound => None,
        };
        if let Some(pending_before) = quit_pending_before {
            // `quit-flag` overlays an externally-mutated atomic
            // (`QuitRequest::request` from a signal handler / host input
            // thread) onto Baton-protected raw storage. While the current
            // thread holds the exclusive World Baton (`&Context`), neither the
            // raw storage nor `drain`/`take_owned` can run concurrently; only
            // `request()` can monotonically raise `owned_pending`
            // (`false -> true`). Bracketing `fast` with `pending_before` and
            // `pending_after` over the Baton-immutable `slow_raw` verifies
            // exact fast/slow agreement whenever no concurrent `C-g` landed
            // inside the read (`pending_before == pending_after`) and for all
            // non-nil/unbound values, while remaining linearizable when a
            // concurrent `C-g` arrives between the two reads (#20387).
            let slow_raw = self.projected_value_raw_for_debug_verify(id, projection);
            let pending_after = self
                .debug_quit_flag_projected_snapshot(id, projection)
                .unwrap_or(false);
            let overlay = |pending: bool| match slow_raw {
                SymbolValueLookup::Bound(v) if pending && v.is_nil() => {
                    SymbolValueLookup::Bound(Value::T)
                }
                other => other,
            };
            let fast_bits = to_bits(fast);
            let expected_before = to_bits(overlay(pending_before));
            let expected_after = to_bits(overlay(pending_after));
            debug_assert!(
                fast_bits == expected_before || fast_bits == expected_after,
                "read_projected_value_fast diverged from projected_value for symbol {:?} \
                 (arm={:?}, fast={:?}, slow_raw={:?}, expected_before={:?}, expected_after={:?}, \
                 pending_before={}, pending_after={})",
                neovm_value::intern::resolve_sym(id),
                projection.arm(),
                fast_bits,
                to_bits(slow_raw),
                expected_before,
                expected_after,
                pending_before,
                pending_after,
            );
            return;
        }
        let slow = self.projected_value(id, projection);
        debug_assert_eq!(
            to_bits(fast),
            to_bits(slow),
            "read_projected_value_fast diverged from projected_value for symbol {:?} (arm={:?})",
            neovm_value::intern::resolve_sym(id),
            projection.arm(),
        );
    }

    /// GNU `find_symbol_value` of the variable PROJECTION wraps, for symbol
    /// ID in the current buffer.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub(crate) fn projected_value(
        &self,
        id: SymId,
        projection: &ThreadProjectionDescriptor,
    ) -> SymbolValueLookup {
        if let Some(slab) = self.owner.slab()
            && let Some(binding) = slab
                .slot(
                    projection.index(),
                    super::owner_bindings::access_channel(&self.edit.buffers, id, projection),
                )
                .value()
        {
            return match binding.bound() {
                Some(value) => SymbolValueLookup::Bound(projection.project_quit_flag_read(value)),
                None => SymbolValueLookup::Unbound,
            };
        }
        let value = match projection.arm() {
            CanonicalArm::Plain => projection.plain_value(),
            CanonicalArm::Localized(blv) => {
                let value = self.obarray.read_projected_localized(
                    id,
                    blv,
                    self.edit.buffers.current_buffer(),
                );
                if value.is_unbound() {
                    value
                } else {
                    self.project_quit_flag_read(id, value)
                }
            }
            CanonicalArm::Forwarded(builtin) => {
                let fwd = builtin.descriptor();
                if fwd.ty() == neovm_value::forward::LispFwdType::Int
                    && let Some(value) = self.derived_memory_use_read(id)
                {
                    return SymbolValueLookup::Bound(value);
                }
                match fwd.load() {
                    Some(value) => value,
                    None => match fwd.as_buffer_obj_fwd() {
                        Some(buf_fwd) => self.builtin_per_buffer_value(buf_fwd),
                        None => Value::UNBOUND,
                    },
                }
            }
        };
        if value.is_unbound() {
            SymbolValueLookup::Unbound
        } else {
            SymbolValueLookup::Bound(value)
        }
    }

    /// `Bvarref`'s void branch: NAME (resolving to RESOLVED) read UNBOUND.
    /// A projected variable answers its canonical value; anything else, and
    /// a void projected variable, signals `void-variable`.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn projected_value_or_void(&self, name: SymId, resolved: SymId) -> EvalResult {
        if let Some(projection) = self.obarray.thread_projection_of(resolved)
            && let SymbolValueLookup::Bound(value) = self.projected_value(resolved, projection)
        {
            return Ok(value);
        }
        Err(signal(
            LispCondition::VoidVariable,
            vec![Value::from_sym_id(name)],
        ))
    }

    /// The current value of a real per-buffer forwarder.
    #[doc(hidden)]
    pub fn builtin_per_buffer_value(&self, buf_fwd: &LispBufferObjFwd) -> Value {
        match buf_fwd.buffer_slot() {
            Some(slot) => self.per_buffer_value(buf_fwd, slot),
            None => Value::UNBOUND,
        }
    }

    /// Run OP with ID's projected cell revealed as the variable it wraps,
    /// then conceal it again over whatever logical arm OP left. ID must be
    /// projected; OP sees exactly the unprojected variable.
    #[inline]
    #[doc(hidden)]
    pub fn with_revealed_projection<R>(&mut self, id: SymId, op: impl FnOnce(&mut Self) -> R) -> R {
        let revealed = self.reveal_projection(id);
        let result = op(self);
        if let Some(revealed) = revealed {
            self.conceal_projection(revealed);
        }
        result
    }

    /// [`Self::with_revealed_projection`] for several variables at once;
    /// IDS that are not projected are skipped.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn with_revealed_projections<R>(
        &mut self,
        ids: &[SymId],
        op: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let revealed: Vec<_> = ids
            .iter()
            .filter_map(|id| self.reveal_projection(*id))
            .collect();
        let result = op(self);
        for revealed in revealed.into_iter().rev() {
            self.conceal_projection(revealed);
        }
        result
    }

    /// The projected variables BUFFER holds a `Localized` local of: what a
    /// reset of BUFFER's locals must see unprojected, so their buffer-local
    /// caches reset with them.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn projected_locals_of(&self, buffer: neovm_edit::buffer::BufferId) -> Vec<SymId> {
        let Some(buffer) = self.edit.buffers.get(buffer) else {
            return Vec::new();
        };
        let mut ids = Vec::new();
        let mut tail = buffer.local_var_alist_value();
        while tail.is_cons() {
            let entry = tail.cons_car();
            if entry.is_cons()
                && let Some(id) = entry.cons_car().as_symbol_id(self.symbol_mode())
                && self.obarray.thread_projection_of(id).is_some()
            {
                ids.push(id);
            }
            tail = tail.cons_cdr();
        }
        ids
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn reveal_projection(
        &mut self,
        id: SymId,
    ) -> Option<neovm_value::symbol::RevealedProjection> {
        self.obarray.reveal_projection(id)
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn conceal_projection(&mut self, revealed: neovm_value::symbol::RevealedProjection) {
        // An alias retires the projection; the variable it names is
        // projected on its own (admission projects bases).
        let _ = self.obarray.conceal_projection(revealed);
    }

    /// `specbind` of a projected variable: a binding of this owner
    /// ([`Context::specbind_owner`]); canonical storage does not change.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn specbind_projected(&mut self, resolved: SymId, value: Value) -> Result<(), Flow> {
        // A bind never touches the shared VOID descriptor: the cell gets
        // its own first.
        match self.obarray.owned_thread_projection(resolved) {
            Some(projection) => self.specbind_owner(resolved, projection, value),
            // Only a projection's header reaches here.
            None => self.specbind_uncached(resolved, value),
        }
    }

    /// `set_internal` of a projected variable once its watchers have run
    /// (`src/data.c:1678-1831`): this owner's binding takes the store when it
    /// binds the channel the store meets, canonical storage otherwise.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn set_projected_internal(
        &mut self,
        sym_id: SymId,
        resolved: SymId,
        value: Value,
        bindflag: SetInternalBind,
    ) -> Result<(), Flow> {
        if let Some(projection) = self.obarray.thread_projection_of(resolved)
            && let Some(slab) = self.owner.slab()
            && let Some(channel) = super::owner_bindings::owner_store_channel(
                slab,
                &self.edit.buffers,
                resolved,
                projection,
                bindflag,
            )
        {
            let site = if bindflag == SetInternalBind::Set {
                super::ForwardStoreSite::Set
            } else {
                super::ForwardStoreSite::Bind
            };
            let stored = super::check_forwarded_store_at(
                &self.obarray,
                &self.edit.buffers,
                &self.specpdl,
                resolved,
                value,
                site,
            )?
            .value();
            if bindflag != SetInternalBind::ThreadSwitch {
                let prev_raw = self
                    .owner
                    .slab()
                    .and_then(|slab| slab.slot(projection.index(), channel).value())
                    .map_or(Value::NIL, super::owner_bindings::SlotValue::get);
                projection.consume_quit_flag_write(prev_raw);
            }
            if let Some(slab) = self.owner.slab_mut() {
                slab.set_slot(
                    projection.index(),
                    channel,
                    super::owner_bindings::SlotState::Bound(super::owner_bindings::SlotValue::new(
                        stored,
                    )),
                );
            }
            let visible = if stored.is_unbound() {
                Value::NIL
            } else {
                stored
            };
            self.publish_runtime_binding_write_by_resolved_id(resolved, visible);
            self.sync_user_test_gc_binding_by_id(resolved);
            return Ok(());
        }
        self.with_revealed_projection(resolved, |ctx| {
            ctx.set_internal_after_watchers(sym_id, value, bindflag)
        })
    }

    /// Panic-recovery restore of a projected variable's binding.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn discard_restore_projected(&mut self, resolved: SymId, saved: Option<Value>) {
        self.with_revealed_projection(resolved, |ctx| {
            ctx.discard_restore_default_binding(resolved, saved)
        });
    }

    /// `variable_watcher_where_for_set_by_id` of a projected variable: the
    /// buffer a `set` of the variable it projects would land in.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn projected_watcher_where(
        &self,
        id: SymId,
        projection: &ThreadProjectionDescriptor,
        current: neovm_edit::buffer::BufferId,
    ) -> Value {
        let in_buffer = match projection.arm() {
            CanonicalArm::Plain => false,
            CanonicalArm::Localized(blv) => {
                // SAFETY: a projection's localized arm names a live record
                // of the obarray's BLV pool; one flag is read.
                let local_if_set = unsafe { (*blv.blv().as_ptr()).local_if_set };
                local_if_set
                    || self
                        .edit
                        .buffers
                        .get(current)
                        .is_some_and(|buf| buf.has_buffer_local_by_sym_id(id))
            }
            CanonicalArm::Forwarded(builtin) => builtin.descriptor().as_buffer_obj_fwd().is_some(),
        };
        if in_buffer {
            Value::make_buffer(current)
        } else {
            Value::NIL
        }
    }
}

/// [`store_runtime_binding`] of a thread-projected variable: GNU
/// `set_internal`'s `SET` (`src/data.c:1678-1831`). OWNER's binding takes
/// the store when it binds the channel the store meets; otherwise the same
/// store runs on the cell revealed as the variable it projects.
#[cold]
#[inline(never)]
pub(super) fn store_projected_runtime_binding(
    obarray: &mut neovm_value::symbol::Obarray,
    buffers: &mut neovm_edit::buffer::BufferManager,
    mut owner: Option<&mut super::owner_bindings::OwnerSlab>,
    specpdl: &[super::SpecBinding],
    sym_id: SymId,
    checked: super::ForwardChecked,
) -> Option<neovm_edit::buffer::BufferId> {
    let mut shadowed = false;
    if let Some(slab) = owner.as_deref_mut()
        && let Some(projection) = obarray.thread_projection_of(sym_id)
    {
        if let Some(channel) = super::owner_bindings::owner_store_channel(
            slab,
            buffers,
            sym_id,
            projection,
            neovm_value::symbol::SetInternalBind::Set,
        ) {
            let prev_raw = slab
                .slot(projection.index(), channel)
                .value()
                .map_or(Value::NIL, super::owner_bindings::SlotValue::get);
            projection.consume_quit_flag_write(prev_raw);
            slab.set_slot(
                projection.index(),
                channel,
                super::owner_bindings::SlotState::Bound(super::owner_bindings::SlotValue::new(
                    checked.value(),
                )),
            );
            return channel.locus();
        }
        shadowed = slab.shadows_buffer_binding(sym_id, buffers.current_buffer_id());
    }
    // A default binding of this owner made in this buffer that
    // `backtrace-eval` has set aside still shadows the buffer's binding, as
    // its `SPECPDL_LET_DEFAULT` entry does for GNU's scan
    // (`let_shadows_buffer_binding_p`, `src/eval.c:3593-3610`): the store
    // lands in the default. The owner's record stands in for that entry.
    let evidence = [super::SpecBinding::LetDefault {
        display_dirty_on_unwind: false,
        sym_id,
        old_value: super::SavedBindingValue::from_plain(Value::UNBOUND),
        buffer_id: super::SavedBufferId::from_option(buffers.current_buffer_id()),
    }];
    let specpdl = if shadowed { &evidence[..] } else { specpdl };
    let locus = obarray.with_revealed_projection(sym_id, |obarray| {
        super::store_runtime_binding(obarray, buffers, None, specpdl, sym_id, checked)
    });
    // A `set` that made the local again gives a binding of this owner whose
    // local was killed its storage back, as `make-local-variable` does
    // (`Context::owner_local_made`).
    if let Some(buffer) = locus
        && let Some(cell) = buffers
            .get(buffer)
            .and_then(|buf| buf.local_variable_binding_cell(sym_id))
        && let Some(slab) = owner
        && let Some(projection) = obarray.thread_projection_of(sym_id)
        && let Some(hidden) = slab.reattach_captured(
            sym_id,
            projection.index(),
            super::owner_bindings::Channel::BufferLocal(buffer),
            checked.value(),
        )
    {
        cell.set_cdr(hidden.get());
    }
    locus
}
