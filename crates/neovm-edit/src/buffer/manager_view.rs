//! Non-swappable exclusive view capabilities for [`BufferManager`] and
//! [`EditRuntime`].
//!
//! `BufferManager` owns the `ColdWorldLease` and per-context buffer selection
//! for its `World`; `EditRuntime` contains `BufferManager` inline alongside
//! `insdel.c` change-combining state. Handing out a raw `&mut BufferManager`
//! or `&mut EditRuntime` allows safe code to `std::mem::swap` two contexts'
//! managers (or swap in a fresh `BufferManager::new()`), cross-linking
//! `World`-owned storage leases and marker/overlay ownership. Likewise,
//! handing out a raw `&mut Buffer` via safe methods allows `std::mem::replace`
//! on a buffer element.
//!
//! `BufferManagerMut` and `EditRuntimeMut` close that surface at compile time:
//!
//! * Both implement `Deref` for shared reads, and deliberately omit
//!   `DerefMut` and any `into_manager` / `into_runtime` escape.
//! * Both forward only the audited in-place mutating methods that callers use.
//! * `BufferManagerMut` exposes at most one `unsafe` element escape
//!   ([`BufferManagerMut::with_buffer_mut_no_swap`]) for sites that do not yet
//!   have a dedicated in-place method; it is closure-scoped with pre/post
//!   `debug_assert!` slot-identity checks, and production call sites are capped
//!   by a shrink-only architecture ratchet.

use std::ops::Deref;

use neovm_value::error::Flow;
use neovm_value::heap_types::LispString;
use neovm_value::intern::SymId;
use neovm_value::symbol::{HostMirrorMask, Obarray};
use neovm_value::tagged::header::MarkerObj;
use neovm_value::value::{RuntimeBindingValue, Value};

use super::buffer::{
    AccessibleBufferRegionSnapshot, BUFFER_SLOT_COUNT, Buffer, BufferId, BufferListing,
    BufferManager, BufferSlot, BufferSlotInfo, InsertionType, MarkerRef,
    OutermostRestrictionResetState, SavedRestrictionState, UndoBoundaryOutcome,
};
use super::edit_runtime::EditRuntime;
use super::edit_transaction::TranspositionAnchorPolicy;
use super::overlay::OverlayModificationHook;
use super::position::{
    CharLen, CharPos0, CharRange, EmacsBytePos, EmacsByteRange, LispCharPos1, TextPositionAnchor,
};
use super::text::backend::ImplementedBufferTextBackendKind;
use super::text_props::CasingPropertyMode;
use super::undo::undo_list_boundary;
use super::{CasifyExpansion, CasifyStorageShape, TextEditRange, TextExtent, TextTransposition};

/// Non-swappable exclusive capability over a [`BufferManager`].
///
/// Implements [`Deref`] for read access to [`BufferManager`], but deliberately
/// omits `DerefMut` and any `&mut BufferManager` unwrap so safe code cannot
/// `std::mem::swap` or `std::mem::replace` the manager across contexts.
#[must_use = "dropping a BufferManagerMut performs no buffer mutation"]
#[derive(Debug)]
pub struct BufferManagerMut<'a> {
    manager: &'a mut BufferManager,
}

static_assertions::assert_not_impl_any!(BufferManagerMut<'static>: Send, Sync, Copy, Clone);

impl<'a> BufferManagerMut<'a> {
    /// Wrap a mutable [`BufferManager`] borrow in a non-swappable capability.
    #[doc(hidden)]
    #[inline(always)]
    pub fn new(manager: &'a mut BufferManager) -> Self {
        Self { manager }
    }

    /// Reborrow this capability for a shorter lifetime without exposing
    /// `&mut BufferManager`.
    #[inline(always)]
    pub fn reborrow(&mut self) -> BufferManagerMut<'_> {
        BufferManagerMut {
            manager: self.manager,
        }
    }

    /// Audited, closure-scoped escape hatch to a mutable [`Buffer`] element
    /// when no in-place method on [`BufferManagerMut`] covers the mutation yet.
    ///
    /// Closure scoping prevents returning `&mut Buffer` past the call site and
    /// allows debug builds to re-verify slot identity (`id` and `undo_state`)
    /// after `f` returns. Production call sites are capped by a shrink-only
    /// architecture ratchet (`buffer_manager_view_ratchet_test`).
    ///
    /// # Safety
    ///
    /// The closure `f` must use the provided `&mut Buffer` strictly for
    /// in-place mutations of the existing buffer slot in this [`BufferManager`]:
    ///
    /// 1. Unconditionally do not `std::mem::swap`, `std::mem::replace`, or move
    ///    `*Buffer` out of its slot — neither with another `BufferManager`,
    ///    another `World`, a standalone [`Buffer::new_standalone`], nor a
    ///    same-`World` temporary (including across GC). Replacing or moving the
    ///    slot breaks the `World`-owned storage lease and marker/overlay
    ///    invariants.
    /// 2. Do not derive a raw pointer from the `&mut Buffer` that is
    ///    dereferenced after `f` returns.
    #[inline]
    pub unsafe fn with_buffer_mut_no_swap<R>(
        &mut self,
        id: BufferId,
        f: impl FnOnce(&mut Buffer) -> R,
    ) -> Option<R> {
        let buf = self.manager.get_mut(id)?;
        #[cfg(debug_assertions)]
        let expected_id = buf.id;
        #[cfg(debug_assertions)]
        let expected_undo = buf.undo_state.clone();
        #[cfg(debug_assertions)]
        debug_assert_eq!(expected_id, id, "buffer slot id mismatch on entry");
        let result = f(buf);
        #[cfg(debug_assertions)]
        if let Some(after) = self.manager.get(id) {
            debug_assert_eq!(
                after.id, expected_id,
                "with_buffer_mut_no_swap caller violated # Safety: buffer slot id changed"
            );
            debug_assert!(
                after.undo_state.shares_with(&expected_undo),
                "with_buffer_mut_no_swap caller violated # Safety: buffer slot was replaced or swapped"
            );
        }
        Some(result)
    }

    #[inline]
    pub fn create_buffer(&mut self, name: &str) -> BufferId {
        self.manager.create_buffer(name)
    }

    /// [`BufferManager::get_or_create_buffer`]: GNU `Fget_buffer_create (NAME, Qnil)`.
    #[inline]
    pub fn get_or_create_buffer(&mut self, name: &str) -> BufferId {
        self.manager.get_or_create_buffer(name)
    }

    /// [`BufferManager::get_or_create_buffer_with_hooks`]: GNU `Fget_buffer_create`.
    #[inline]
    pub fn get_or_create_buffer_with_hooks(
        &mut self,
        name: &str,
        hooks: super::BufferCreationHooks,
    ) -> super::BufferAcquisition {
        self.manager.get_or_create_buffer_with_hooks(name, hooks)
    }

    /// [`BufferManager::acquire_minibuffer`]: GNU `get_minibuffer`.
    #[inline]
    pub fn acquire_minibuffer(
        &mut self,
        depth: super::MinibufferDepth,
    ) -> super::MinibufferAcquisition {
        self.manager.acquire_minibuffer(depth)
    }

    /// [`BufferManager::inactive_minibuffer`]: ` *Minibuf-0*` for a new
    /// mini-window.
    #[inline]
    pub fn inactive_minibuffer(&mut self) -> super::PooledMinibuffer {
        self.manager.inactive_minibuffer()
    }

    #[inline]
    pub fn create_buffer_with_hook_inhibition(
        &mut self,
        name: &str,
        inhibit_buffer_hooks: bool,
    ) -> BufferId {
        self.manager
            .create_buffer_with_hook_inhibition(name, inhibit_buffer_hooks)
    }

    #[inline]
    pub fn note_buffer_order_tail(&mut self, id: BufferId) -> bool {
        self.manager.note_buffer_order_tail(id)
    }

    #[inline]
    pub fn note_buffer_order_after(&mut self, id: BufferId, after: BufferId) -> bool {
        self.manager.note_buffer_order_after(id, after)
    }

    #[inline]
    pub fn note_buffer_display(&mut self, id: BufferId) -> Option<BufferListing> {
        self.manager.note_buffer_display(id)
    }

    // No production switch of the current buffer here: a Context's host
    // mirrors must follow it, so every switch goes through
    // `Context::select_current_buffer` (GNU `set_buffer_internal_2`).

    /// Make ID current when no buffer is, or record it as selected when it
    /// already is current (make-frame). Neither case changes which buffer's
    /// local bindings are visible, so nothing that follows the current
    /// buffer can go stale; any other switch is refused and returns false.
    pub fn adopt_current_buffer(&mut self, id: BufferId) -> bool {
        let from_none = match self.manager.current_buffer_id() {
            Some(current) if current != id => return false,
            current => current.is_none(),
        };
        // No Context is here to republish, so nothing this adoption does may
        // pay a mirror debt. From no current buffer, whatever the last one
        // held may still show in a host mirror: every mirror is owed. Onto
        // the buffer already current, the raw switch hands out what an
        // earlier adoption owed; owe it again (lead #22357 N1).
        let owed = if from_none {
            HostMirrorMask::ALL
        } else {
            self.manager.host_mirrors_owed()
        };
        let adopted = self.manager.switch_current(id);
        if adopted && !owed.is_empty() {
            self.manager.owe_host_mirrors(owed);
        }
        adopted
    }

    /// Raw switch for split-state test fixtures that have no Context.
    #[cfg(any(test, feature = "test-support"))]
    pub fn switch_current_as_for_test(
        &mut self,
        id: BufferId,
        recording: super::buffer::BufferRecording,
    ) -> bool {
        self.manager.switch_current_as(id, recording) != super::buffer::BufferSwitch::Deleted
    }

    #[inline]
    pub fn kill_buffer(&mut self, id: BufferId) -> bool {
        self.manager.kill_buffer(id)
    }

    #[inline]
    pub fn kill_buffer_collect(&mut self, id: BufferId) -> Option<Vec<BufferId>> {
        self.manager.kill_buffer_collect(id)
    }

    #[inline]
    pub fn buffer_list_cursor(&mut self) -> impl Iterator<Item = BufferId> + use<> {
        self.manager.buffer_list_cursor()
    }

    #[inline]
    pub fn clear_buffer_labeled_restrictions(&mut self, buffer_id: BufferId) -> Option<()> {
        self.manager.clear_buffer_labeled_restrictions(buffer_id)
    }

    #[inline]
    pub fn goto_buffer_emacs_byte_pos(
        &mut self,
        id: BufferId,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.manager.goto_buffer_emacs_byte_pos(id, pos)
    }

    #[inline]
    pub fn set_buffer_point_anchor(
        &mut self,
        id: BufferId,
        point: TextPositionAnchor,
    ) -> Option<TextPositionAnchor> {
        self.manager.set_buffer_point_anchor(id, point)
    }

    #[inline]
    pub fn note_overlay_modification(&mut self, id: BufferId) -> Option<()> {
        self.manager.note_overlay_modification(id)
    }

    #[inline]
    pub fn delete_all_buffer_overlays(&mut self, id: BufferId) -> Option<()> {
        self.manager.delete_all_buffer_overlays(id)
    }

    #[inline]
    pub fn replace_contents(
        &mut self,
        permit: &super::ModificationPermit,
        text: &str,
    ) -> Option<()> {
        self.manager.replace_contents(permit, text)
    }

    #[inline]
    pub fn replace_contents_lisp(
        &mut self,
        permit: &super::ModificationPermit,
        text: &LispString,
    ) -> Option<()> {
        self.manager.replace_contents_lisp(permit, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn replace_buffer_contents(&mut self, id: BufferId, text: &str) -> Option<()> {
        self.manager.replace_buffer_contents(id, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn replace_buffer_contents_lisp_string(
        &mut self,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        self.manager.replace_buffer_contents_lisp_string(id, text)
    }

    #[inline]
    pub fn clear_buffer_local_properties(
        &mut self,
        id: BufferId,
        obarray: &mut Obarray,
        kill_permanent: bool,
    ) -> Option<()> {
        self.manager
            .clear_buffer_local_properties(id, obarray, kill_permanent)
    }

    #[inline]
    pub fn clear_inserted_plain_text_properties_in_char_range(
        &mut self,
        id: BufferId,
        char_range: CharRange,
    ) -> Option<()> {
        self.manager
            .clear_inserted_plain_text_properties_in_char_range(id, char_range)
    }

    #[inline]
    pub fn set_buffer_multibyte_flag(&mut self, id: BufferId, flag: bool) -> Option<()> {
        self.manager.set_buffer_multibyte_flag(id, flag)
    }

    // Used by RawUnibyteCodingProbeGuard through its host's exclusive view.
    #[inline]
    pub(super) fn enter_raw_unibyte_coding_probe_internal(&mut self, id: BufferId) -> Option<bool> {
        self.manager.enter_raw_unibyte_coding_probe_internal(id)
    }

    #[inline]
    pub(super) fn exit_raw_unibyte_coding_probe_internal(
        &mut self,
        id: BufferId,
        saved_multibyte: bool,
    ) {
        self.manager
            .exit_raw_unibyte_coding_probe_internal(id, saved_multibyte);
    }

    #[inline]
    pub fn set_buffer_modified_flag(&mut self, id: BufferId, flag: bool) -> Option<()> {
        self.manager.set_buffer_modified_flag(id, flag)
    }

    #[inline]
    pub fn set_buffer_auto_saved(&mut self, id: BufferId) -> Option<()> {
        self.manager.set_buffer_auto_saved(id)
    }

    #[inline]
    pub fn set_buffer_file_name(&mut self, id: BufferId, file_name: Value) -> Option<()> {
        self.manager.set_buffer_file_name(id, file_name)
    }

    #[inline]
    pub fn rename_buffer(&mut self, id: BufferId, name: Value) -> Option<()> {
        self.manager.rename_buffer(id, name)
    }

    #[inline]
    pub fn set_buffer_mark_emacs_byte_pos(
        &mut self,
        id: BufferId,
        pos: EmacsBytePos,
    ) -> Option<()> {
        self.manager.set_buffer_mark_emacs_byte_pos(id, pos)
    }

    #[inline]
    pub fn set_buffer_last_window_start(
        &mut self,
        id: BufferId,
        lisp_char_pos: LispCharPos1,
    ) -> Option<()> {
        self.manager.set_buffer_last_window_start(id, lisp_char_pos)
    }

    #[inline]
    pub fn set_buffer_last_selected_window(
        &mut self,
        id: BufferId,
        window: Option<crate::emacs_core::display_metrics::WindowId>,
    ) -> Option<()> {
        self.manager.get_mut(id)?.set_last_selected_window(window);
        Some(())
    }

    #[inline]
    pub fn clear_buffer_mark(&mut self, id: BufferId) -> Option<()> {
        self.manager.clear_buffer_mark(id)
    }

    #[inline]
    pub fn set_buffer_local_property(
        &mut self,
        id: BufferId,
        name: &str,
        value: Value,
    ) -> Option<()> {
        self.manager.set_buffer_local_property(id, name, value)
    }

    #[inline]
    pub fn set_buffer_local_property_by_sym_id(
        &mut self,
        id: BufferId,
        sym_id: SymId,
        value: Value,
    ) -> Option<()> {
        self.manager
            .set_buffer_local_property_by_sym_id(id, sym_id, value)
    }

    #[inline]
    pub fn set_current_local_map(&mut self, keymap: Value) -> Option<()> {
        self.manager.set_current_local_map(keymap)
    }

    #[inline]
    pub fn set_buffer_local_void_property_by_sym_id(
        &mut self,
        id: BufferId,
        sym_id: SymId,
    ) -> Option<()> {
        self.manager
            .set_buffer_local_void_property_by_sym_id(id, sym_id)
    }

    #[inline]
    pub fn remove_buffer_local_property(
        &mut self,
        id: BufferId,
        name: &str,
    ) -> Option<Option<RuntimeBindingValue>> {
        self.manager.remove_buffer_local_property(id, name)
    }

    #[inline]
    pub fn add_undo_boundary(&mut self, id: BufferId) -> Option<UndoBoundaryOutcome> {
        self.manager.add_undo_boundary(id)
    }

    #[inline]
    pub fn record_undo_point_before_command(&mut self, id: BufferId) -> Option<()> {
        self.manager.record_undo_point_before_command(id)
    }

    /// Record first-change before coding suppresses per-refill undo. The
    /// final grouped insertion runs ordinary point recording afterward.
    #[doc(hidden)]
    pub fn prepare_coding_insert_undo(&mut self, id: BufferId) -> Option<()> {
        self.manager.get_mut(id)?.undo_prepare_coding_insert();
        Some(())
    }

    /// Record coding's grouped insertion after restoring its retained list.
    #[doc(hidden)]
    pub fn record_coding_insert_undo(
        &mut self,
        id: BufferId,
        from: CharPos0,
        produced: CharLen,
    ) -> Option<()> {
        let buffer = self.manager.get_mut(id)?;
        buffer.undo_prepare_change(from);
        let mut undo = buffer.get_undo_list();
        super::undo::undo_list_record_insert(&mut undo, from, produced);
        buffer.set_undo_list(undo);
        Some(())
    }

    #[inline]
    pub fn restore_buffer_emacs_byte_restriction(
        &mut self,
        id: BufferId,
        range: EmacsByteRange,
    ) -> Option<()> {
        self.manager
            .restore_buffer_emacs_byte_restriction(id, range)
    }

    #[inline]
    pub fn restore_buffer_accessible_region(
        &mut self,
        id: BufferId,
        snapshot: AccessibleBufferRegionSnapshot,
    ) -> Option<()> {
        self.manager.restore_buffer_accessible_region(id, snapshot)
    }

    #[inline]
    pub fn restore_buffer_accessible_region_with_current_full_end(
        &mut self,
        id: BufferId,
        snapshot: AccessibleBufferRegionSnapshot,
    ) -> Option<()> {
        self.manager
            .restore_buffer_accessible_region_with_current_full_end(id, snapshot)
    }

    #[inline]
    pub fn save_current_restriction_state(&mut self) -> Option<SavedRestrictionState> {
        self.manager.save_current_restriction_state()
    }

    #[inline]
    pub fn reset_outermost_restrictions(&mut self) -> OutermostRestrictionResetState {
        self.manager.reset_outermost_restrictions()
    }

    #[inline]
    pub fn restore_outermost_restrictions(&mut self, state: OutermostRestrictionResetState) {
        self.manager.restore_outermost_restrictions(state)
    }

    #[inline]
    pub fn restore_saved_restriction_state(&mut self, saved: SavedRestrictionState) {
        self.manager.restore_saved_restriction_state(saved)
    }

    #[inline]
    pub fn internal_labeled_narrow_to_emacs_byte_range(
        &mut self,
        buffer_id: BufferId,
        range: EmacsByteRange,
        label: Value,
    ) -> Option<()> {
        self.manager
            .internal_labeled_narrow_to_emacs_byte_range(buffer_id, range, label)
    }

    #[inline]
    pub fn internal_labeled_widen(&mut self, buffer_id: BufferId, label: &Value) -> Option<()> {
        self.manager.internal_labeled_widen(buffer_id, label)
    }

    #[inline]
    pub fn configure_buffer_undo_list(&mut self, id: BufferId, value: Value) -> Option<()> {
        self.manager.configure_buffer_undo_list(id, value)
    }

    #[inline]
    pub fn create_marker_at_anchor(
        &mut self,
        buffer_id: BufferId,
        position: TextPositionAnchor,
        insertion_type: InsertionType,
    ) -> *mut MarkerObj {
        self.manager
            .create_marker_at_anchor(buffer_id, position, insertion_type)
    }

    #[inline]
    pub fn move_marker_ref_to_anchor(
        &mut self,
        buffer_id: BufferId,
        marker: MarkerRef,
        position: TextPositionAnchor,
    ) -> Option<()> {
        self.manager
            .move_marker_ref_to_anchor(buffer_id, marker, position)
    }

    #[inline]
    pub fn set_buffer_default_slot(&mut self, info: &BufferSlotInfo, value: Value) {
        self.manager.set_buffer_default_slot(info, value)
    }

    #[inline]
    pub fn remove_marker(&mut self, marker: MarkerRef) {
        self.manager.remove_marker(marker)
    }

    #[inline]
    pub fn insert_text(&mut self, permit: &super::ModificationPermit, text: &str) -> Option<()> {
        self.manager.insert_text(permit, text)
    }

    #[inline]
    pub(crate) fn insert_lisp_string_into_buffer(
        &mut self,
        permit: &super::ModificationPermit,
        text: &LispString,
    ) -> Option<()> {
        self.manager.insert_lisp_string_into_buffer(permit, text)
    }

    #[inline]
    pub(crate) fn insert_measured_emacs_bytes_into_buffer(
        &mut self,
        permit: &super::ModificationPermit,
        bytes: &[u8],
        char_len: super::CharLen,
    ) -> Option<()> {
        self.manager
            .insert_measured_emacs_bytes_into_buffer(permit, bytes, char_len)
    }

    #[inline]
    pub fn insert_text_before_markers(
        &mut self,
        permit: &super::ModificationPermit,
        text: &str,
    ) -> Option<()> {
        self.manager.insert_text_before_markers(permit, text)
    }

    #[inline]
    pub fn delete_emacs_bytes(
        &mut self,
        permit: &super::ModificationPermit,
        byte_range: EmacsByteRange,
    ) -> Option<()> {
        self.manager.delete_emacs_bytes(permit, byte_range)
    }

    #[inline]
    pub fn delete_measured(
        &mut self,
        permit: &super::ModificationPermit,
        range: TextEditRange,
    ) -> Option<()> {
        self.manager.delete_measured(permit, range)
    }

    #[inline]
    pub fn replace_emacs_bytes(
        &mut self,
        permit: &super::ModificationPermit,
        byte_range: EmacsByteRange,
        text: &LispString,
    ) -> Option<()> {
        self.manager.replace_emacs_bytes(permit, byte_range, text)
    }

    #[inline]
    pub fn replace_measured(
        &mut self,
        permit: &super::ModificationPermit,
        range: TextEditRange,
        text: &LispString,
    ) -> Option<TextExtent> {
        self.manager.replace_measured(permit, range, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn insert_into_buffer(&mut self, id: BufferId, text: &str) -> Option<()> {
        self.manager.insert_into_buffer(id, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn insert_lisp_string_into_buffer_for_fixture(
        &mut self,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        self.manager
            .insert_lisp_string_into_buffer_for_fixture(id, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn insert_into_buffer_before_markers(&mut self, id: BufferId, text: &str) -> Option<()> {
        self.manager.insert_into_buffer_before_markers(id, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn insert_lisp_string_into_buffer_before_markers_for_fixture(
        &mut self,
        id: BufferId,
        text: &LispString,
    ) -> Option<()> {
        self.manager
            .insert_lisp_string_into_buffer_before_markers_for_fixture(id, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn delete_buffer_emacs_byte_range(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
    ) -> Option<()> {
        self.manager.delete_buffer_emacs_byte_range(id, byte_range)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn delete_buffer_measured_region(
        &mut self,
        id: BufferId,
        range: TextEditRange,
    ) -> Option<()> {
        self.manager.delete_buffer_measured_region(id, range)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn replace_buffer_emacs_byte_range_lisp_string(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
        text: &LispString,
    ) -> Option<()> {
        self.manager
            .replace_buffer_emacs_byte_range_lisp_string(id, byte_range, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[inline]
    pub fn replace_buffer_measured_region_lisp_string(
        &mut self,
        id: BufferId,
        range: TextEditRange,
        text: &LispString,
    ) -> Option<TextExtent> {
        self.manager
            .replace_buffer_measured_region_lisp_string(id, range, text)
    }

    #[doc(hidden)]
    #[inline]
    pub fn casify_replace_buffer_region_with_expansions(
        &mut self,
        permit: &super::ModificationPermit,
        byte_range: EmacsByteRange,
        text: &LispString,
        expansions: &[CasifyExpansion],
        storage_shape: CasifyStorageShape,
        properties: &CasingPropertyMode<'_>,
    ) -> Result<(), Flow> {
        self.manager.casify_replace_buffer_region_with_expansions(
            permit,
            byte_range,
            text,
            expansions,
            storage_shape,
            properties,
        )
    }

    #[inline]
    pub fn expose_empty_unibyte_buffer_bytes(&mut self, id: BufferId, bytes: &[u8]) -> Option<()> {
        self.manager.expose_empty_unibyte_buffer_bytes(id, bytes)
    }

    #[inline]
    pub fn seed_default_slot_into_unset_buffers(&mut self, slot: BufferSlot, value: Value) {
        self.manager
            .seed_default_slot_into_unset_buffers(slot, value)
    }

    #[inline]
    pub fn set_default_text_backend_kind(&mut self, kind: ImplementedBufferTextBackendKind) {
        self.manager.set_default_text_backend_kind(kind)
    }

    #[inline]
    pub fn transpose_buffer_regions(
        &mut self,
        permit: &super::ModificationPermit,
        transposition: TextTransposition,
        anchor_policy: TranspositionAnchorPolicy,
    ) -> Option<()> {
        self.manager
            .transpose_buffer_regions(permit, transposition, anchor_policy)
    }

    #[inline]
    pub fn with_preserved_modification_state<R>(
        &mut self,
        id: BufferId,
        operation: impl FnOnce(BufferManagerMut<'_>) -> R,
    ) -> Option<R> {
        self.manager
            .with_preserved_modification_state(id, |manager| {
                operation(BufferManagerMut::new(manager))
            })
    }

    #[inline]
    pub fn widen_buffer(&mut self, id: BufferId) -> Option<()> {
        self.manager.get_mut(id)?.widen();
        Some(())
    }

    #[inline]
    pub fn widen_and_goto_end(&mut self, id: BufferId) -> Option<()> {
        let buf = self.manager.get_mut(id)?;
        buf.widen();
        let end = buf.point_max_emacs_byte_pos();
        buf.goto_emacs_byte_pos(end);
        Some(())
    }

    #[inline]
    pub fn clear_buffer_text_and_reset_point(&mut self, id: BufferId) -> Option<()> {
        super::permit::skip_owners::buffer_reset::clear(self.manager, id)
    }

    #[inline]
    pub fn append_undo_list_boundary_to_current(&mut self) {
        if let Some(buf) = self.manager.current_buffer_mut() {
            let mut ul = buf.get_undo_list();
            undo_list_boundary(&mut ul);
            buf.set_undo_list(ul);
        }
    }

    #[inline]
    pub fn set_buffer_undo_list(&mut self, id: BufferId, value: Value) -> Option<()> {
        self.manager.get_mut(id)?.set_undo_list(value);
        Some(())
    }

    #[inline]
    pub fn kill_all_buffer_local_variables(
        &mut self,
        id: BufferId,
        obarray: &mut Obarray,
        kill_permanent: bool,
        buffer_defaults: &[Value; BUFFER_SLOT_COUNT],
    ) -> Option<()> {
        self.manager.get_mut(id)?.kill_all_local_variables(
            obarray,
            kill_permanent,
            buffer_defaults,
        );
        Some(())
    }

    #[inline]
    pub fn put_buffer_text_property_in_emacs_byte_range(
        &mut self,
        id: BufferId,
        range: EmacsByteRange,
        prop: Value,
        val: Value,
    ) -> Option<()> {
        self.manager
            .get_mut(id)?
            .text_props_put_property_in_emacs_byte_range(range, prop, val);
        Some(())
    }

    #[inline]
    pub fn set_buffer_slot(&mut self, id: BufferId, slot: BufferSlot, value: Value) -> Option<()> {
        self.manager.get_mut(id)?.set_slot(slot, value);
        Some(())
    }

    #[inline]
    pub fn set_buffer_slot_local(
        &mut self,
        id: BufferId,
        slot: BufferSlot,
        value: Value,
    ) -> Option<()> {
        let buf = self.manager.get_mut(id)?;
        buf.set_slot(slot, value);
        buf.set_slot_local_flag(slot, true);
        Some(())
    }

    #[inline]
    pub(crate) fn register_marker_value_at_emacs_byte_pos(
        &mut self,
        marker: &Value,
        buffer_id: Option<BufferId>,
        byte_pos: Option<EmacsBytePos>,
    ) {
        self.manager
            .register_marker_value_at_emacs_byte_pos(marker, buffer_id, byte_pos);
    }
}

impl Deref for BufferManagerMut<'_> {
    type Target = BufferManager;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.manager
    }
}

/// Non-swappable exclusive capability over an [`EditRuntime`].
///
/// Implements [`Deref`] for read access to [`EditRuntime`], but deliberately
/// omits `DerefMut` and any `&mut EditRuntime` / `&mut BufferManager` unwrap.
/// Mutable buffer access goes through [`EditRuntimeMut::buffers_mut`], which
/// returns a [`BufferManagerMut`].
#[must_use = "dropping an EditRuntimeMut performs no edit mutation"]
#[derive(Debug)]
pub struct EditRuntimeMut<'a> {
    runtime: &'a mut EditRuntime,
}

static_assertions::assert_not_impl_any!(EditRuntimeMut<'static>: Send, Sync, Copy, Clone);

impl<'a> EditRuntimeMut<'a> {
    /// Wrap a mutable [`EditRuntime`] borrow in a non-swappable capability.
    #[doc(hidden)]
    #[inline(always)]
    pub fn new(runtime: &'a mut EditRuntime) -> Self {
        Self { runtime }
    }

    /// Reborrow this capability for a shorter lifetime without exposing
    /// `&mut EditRuntime`.
    #[inline(always)]
    pub fn reborrow(&mut self) -> EditRuntimeMut<'_> {
        EditRuntimeMut {
            runtime: self.runtime,
        }
    }

    /// Mutable capability over the contained [`BufferManager`].
    #[inline(always)]
    pub fn buffers_mut(&mut self) -> BufferManagerMut<'_> {
        BufferManagerMut::new(&mut self.runtime.buffers)
    }

    #[inline]
    pub fn set_combine_after_change_buffer(&mut self, value: Option<BufferId>) {
        self.runtime.set_combine_after_change_buffer(value)
    }

    #[inline]
    pub fn push_combine_after_change_record(&mut self, record: (i64, i64, i64)) {
        self.runtime.combine_after_change_list_mut().push(record);
    }

    #[inline]
    pub fn clear_combine_after_change_list(&mut self) {
        self.runtime.combine_after_change_list_mut().clear();
    }

    #[inline]
    pub fn set_combine_after_change_list(&mut self, value: Vec<(i64, i64, i64)>) {
        self.runtime.set_combine_after_change_list(value)
    }

    #[inline]
    pub fn clear_last_overlay_modification_hooks(&mut self) {
        self.runtime.last_overlay_modification_hooks_mut().clear();
    }

    #[inline]
    pub fn set_last_overlay_modification_hooks(&mut self, value: Vec<OverlayModificationHook>) {
        self.runtime.set_last_overlay_modification_hooks(value)
    }

    #[inline]
    pub fn set_interval_insert_behind_hooks(&mut self, value: Value) {
        self.runtime.set_interval_insert_behind_hooks(value)
    }

    #[inline]
    pub fn set_interval_insert_in_front_hooks(&mut self, value: Value) {
        self.runtime.set_interval_insert_in_front_hooks(value)
    }
}

impl Deref for EditRuntimeMut<'_> {
    type Target = EditRuntime;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.runtime
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_manager_mut_supports_in_place_edits_and_deref_reads() {
        crate::test_utils::init_test_tracing();
        let mut manager = BufferManager::new();
        let mut view = BufferManagerMut::new(&mut manager);

        let id = view.create_buffer("view-test");
        assert_eq!(view.replace_buffer_contents(id, "hello world"), Some(()));
        assert_eq!(
            view.goto_buffer_emacs_byte_pos(id, EmacsBytePos::new(5)),
            Some(EmacsBytePos::new(5))
        );
        // SAFETY: in-place read/mutation of the existing buffer slot only.
        let byte_len = unsafe { view.with_buffer_mut_no_swap(id, |b| b.buffer_string().len()) };
        assert_eq!(byte_len, Some(11));

        let buf = view.get(id).expect("buffer exists");
        assert_eq!(buf.buffer_string(), "hello world");
        assert_eq!(buf.point_emacs_byte_pos(), EmacsBytePos::new(5));
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "buffer slot was replaced or swapped")]
    fn with_buffer_mut_no_swap_debug_assert_catches_same_id_replace() {
        crate::test_utils::init_test_tracing();
        let mut manager = BufferManager::new();
        let mut view = BufferManagerMut::new(&mut manager);
        let id = view.create_buffer("debug-replace-check");

        // SAFETY: intentionally violating # Safety in a debug-only `#[should_panic]`
        // test to verify the post-closure `debug_assert!` detects same-id replacement.
        unsafe {
            let _ = view.with_buffer_mut_no_swap(id, |buf| {
                let _old =
                    std::mem::replace(buf, Buffer::new_standalone(id, Value::string("fake")));
            });
        }
    }

    /// An adoption from no current buffer owes every host mirror (lead
    /// #22248 N-a): no Context is there to republish what the last buffer
    /// left in a mirror. The next real switch hands the debt out once.
    #[test]
    fn an_adoption_from_no_buffer_owes_every_mirror_to_the_next_switch() {
        use super::super::buffer::{BufferRecording, BufferSwitch};
        use neovm_value::symbol::HostMirrorMask;
        crate::test_utils::init_test_tracing();
        let mut manager = BufferManager::new();
        let mut view = BufferManagerMut::new(&mut manager);
        let a = view.create_buffer("owed-a");
        let b = view.create_buffer("owed-b");
        // Killing the initial current buffer leaves no buffer current.
        let initial = view
            .current_buffer_id()
            .expect("a new manager has a current buffer");
        assert!(view.kill_buffer(initial));
        assert_eq!(view.current_buffer_id(), None);
        assert!(view.adopt_current_buffer(a));
        assert_eq!(
            view.manager
                .switch_current_as(b, BufferRecording::Unrecorded),
            BufferSwitch::Selected {
                host_mirrors: HostMirrorMask::ALL
            }
        );
        assert_eq!(
            view.manager
                .switch_current_as(a, BufferRecording::Unrecorded),
            BufferSwitch::Selected {
                host_mirrors: HostMirrorMask::EMPTY
            },
            "paid once"
        );
    }

    /// A second adoption of the buffer already current (another opening
    /// frame, with no switch between) keeps the debt: no Context republishes
    /// there either. RED at aab8e4cb96 (lead #22357 N1): the same-buffer
    /// adopt went through the raw switch, which handed the owed mask out to
    /// nobody, and the next switch owed nothing.
    #[test]
    fn a_second_adoption_of_the_current_buffer_keeps_the_owed_mirrors() {
        use super::super::buffer::{BufferRecording, BufferSwitch};
        use neovm_value::symbol::HostMirrorMask;
        crate::test_utils::init_test_tracing();
        let mut manager = BufferManager::new();
        let mut view = BufferManagerMut::new(&mut manager);
        let a = view.create_buffer("re-adopt-a");
        let b = view.create_buffer("re-adopt-b");
        // Killing the initial current buffer leaves no buffer current.
        let initial = view
            .current_buffer_id()
            .expect("a new manager has a current buffer");
        assert!(view.kill_buffer(initial));
        assert_eq!(view.current_buffer_id(), None);
        assert!(view.adopt_current_buffer(a));
        assert!(view.adopt_current_buffer(a), "the same buffer again");
        assert_eq!(
            view.manager
                .switch_current_as(b, BufferRecording::Unrecorded),
            BufferSwitch::Selected {
                host_mirrors: HostMirrorMask::ALL
            }
        );
    }

    #[test]
    fn edit_runtime_mut_forwards_buffers_and_change_hooks() {
        crate::test_utils::init_test_tracing();
        let mut runtime = EditRuntime::new(BufferManager::new());
        let mut edit = EditRuntimeMut::new(&mut runtime);

        let id = edit.buffers_mut().create_buffer("edit-view-test");
        edit.set_combine_after_change_buffer(Some(id));
        edit.push_combine_after_change_record((0, 0, 5));
        edit.set_interval_insert_behind_hooks(Value::T);
        edit.set_interval_insert_in_front_hooks(Value::NIL);

        assert_eq!(edit.combine_after_change_buffer(), Some(id));
        assert_eq!(edit.combine_after_change_list().as_slice(), &[(0, 0, 5)]);
        assert_eq!(edit.interval_insert_behind_hooks(), Value::T);
        assert_eq!(edit.interval_insert_in_front_hooks(), Value::NIL);
        assert!(edit.buffers.get(id).is_some());

        edit.clear_combine_after_change_list();
        assert!(edit.combine_after_change_list().is_empty());
        edit.clear_last_overlay_modification_hooks();
        assert!(edit.last_overlay_modification_hooks().is_empty());
    }
}
