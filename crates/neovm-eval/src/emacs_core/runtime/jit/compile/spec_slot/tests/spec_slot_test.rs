//! `SpecSlot` v2 (S0.8): the four words at the offsets generated code bakes,
//! the slot kind of every site kind, the immutable subr words, and the
//! direct entry armed after its leaf and cleared before it.

use super::*;
use crate::emacs_core::eval::subr_abi::SubrValueExt;

fn word_at(slot: &SpecSlot, offset: usize) -> u64 {
    // SAFETY: `offset` is one of the const-asserted word offsets.
    unsafe {
        std::ptr::from_ref(slot)
            .cast::<u8>()
            .add(offset)
            .cast::<u64>()
            .read()
    }
}

#[test]
fn the_four_words_sit_where_generated_code_reads_them() {
    let slot = SpecSlot::at_epoch(0x1234);
    let leaf = 0x7f00_0000_1000usize as *const CompiledLeaf;
    let consts = 0x7f00_0000_2000usize as *const Value;
    let entry = 0x7f00_0000_3000usize as *const u8;
    // SAFETY: dummy aligned pointers are stored only to verify layout offsets and cleared before drop.
    unsafe {
        slot.arm_leaf(leaf, consts, false, false, true);
        slot.arm_direct_entry(entry);
    }
    assert_eq!(word_at(&slot, SPEC_SLOT_EPOCH_OFFSET), 0x1234);
    assert_eq!(word_at(&slot, SPEC_SLOT_LEAF_OFFSET), leaf as u64);
    assert_eq!(
        word_at(&slot, SPEC_SLOT_KEY_OFFSET),
        consts as u64 | SpecSlot::KEY_REGISTER
    );
    assert_eq!(word_at(&slot, SPEC_SLOT_DIRECT_ENTRY_OFFSET), entry as u64);
    assert_eq!(slot.direct_entry(), entry);
    // The clear drops all three leaf words (the direct entry first).
    slot.clear_leaf();
    for off in [
        SPEC_SLOT_LEAF_OFFSET,
        SPEC_SLOT_KEY_OFFSET,
        SPEC_SLOT_DIRECT_ENTRY_OFFSET,
    ] {
        assert_eq!(word_at(&slot, off), 0, "offset {off}");
    }
    assert_eq!(word_at(&slot, SPEC_SLOT_EPOCH_OFFSET), 0x1234, "epoch kept");
}

#[test]
fn every_site_kind_names_its_slot_kind() {
    let subr_kinds = [
        SpecCalleeKind::SubrGeneral,
        SpecCalleeKind::PredRecordp,
        SpecCalleeKind::PredSymbolWithPos,
        SpecCalleeKind::PredTypeOf,
        SpecCalleeKind::PredClTypeOf,
        SpecCalleeKind::PredFboundp,
        SpecCalleeKind::PredAutoloadDoLoad,
        SpecCalleeKind::EqInclProps,
        SpecCalleeKind::ArithIntrinsic { op: 0 },
        SpecCalleeKind::CbsymTierA { which: 0 },
        SpecCalleeKind::CbsymFastMove {
            op: CbsymMoveOp::ForwardChar,
        },
        SpecCalleeKind::CbsymTierB,
    ];
    assert_eq!(SpecCalleeKind::Bytecode.slot_kind(), SpecSlotKind::Bytecode);
    for kind in subr_kinds {
        assert_eq!(kind.slot_kind(), SpecSlotKind::Subr, "{kind:?}");
    }
}

#[test]
fn a_subr_general_or_fboundp_slot_carries_its_binding_and_the_others_are_empty() {
    let expected = <neovm_value::value::Value as SubrValueExt>::subr_from_sym_id(
        neovm_value::intern::intern("car"),
    )
    .bits() as u64;
    let bound = SpecSlot::for_site(SpecCalleeKind::SubrGeneral, 7, 42, expected);
    assert!(bound.holds_subr_binding());
    // SAFETY: test placeholder id, never resolved (peer seal N8).
    assert_eq!(
        bound.subr_binding(),
        (unsafe { SymId::from_raw(42) }, expected)
    );
    assert_eq!(word_at(&bound, SPEC_SLOT_EPOCH_OFFSET), 7);
    assert!(bound.direct_entry().is_null());
    // `PredFboundp` binds too: its dedicated 4-argument shim recovers the
    // `(symbol, expected)` pair from the slot instead of carrying it as
    // arguments, so `subr_spec_armed` can re-arm the site after an epoch
    // move (`SpecSlot::for_site`'s doc).
    let fboundp = SpecSlot::for_site(SpecCalleeKind::PredFboundp, 8, 43, expected);
    assert!(fboundp.holds_subr_binding());
    // SAFETY: test placeholder id, never resolved (peer seal N8).
    assert_eq!(
        fboundp.subr_binding(),
        (unsafe { SymId::from_raw(43) }, expected)
    );
    assert_eq!(word_at(&fboundp, SPEC_SLOT_EPOCH_OFFSET), 8);
    assert!(fboundp.direct_entry().is_null());
    for kind in [
        SpecCalleeKind::Bytecode,
        SpecCalleeKind::PredRecordp,
        SpecCalleeKind::EqInclProps,
    ] {
        let slot = SpecSlot::for_site(kind, 9, 42, expected);
        assert!(!slot.holds_subr_binding(), "{kind:?}");
        assert!(slot.leaf_ptr().is_null());
        assert_eq!(word_at(&slot, SPEC_SLOT_KEY_OFFSET), 0);
        assert_eq!(word_at(&slot, SPEC_SLOT_EPOCH_OFFSET), 9);
    }
}

/// The direct entry goes with a cached, exact-arity, frameless register-ABI
/// leaf: armed without one (a debug assertion) it would let a site enter
/// nothing, or a body of the other ABI.
#[cfg(debug_assertions)]
#[test]
fn a_direct_entry_needs_its_leaf_and_a_frameless_key() {
    let slot = SpecSlot::at_epoch(1);
    let entry = 0x7f00_0000_3000usize as *const u8;
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            // SAFETY: expected to panic in debug_assert before storing; never called.
            slot.arm_direct_entry(entry)
        }))
        .is_err(),
        "no leaf cached"
    );
    let leaf = 0x7f00_0000_1000usize as *const CompiledLeaf;
    let consts = 0x7f00_0000_2000usize as *const Value;
    // SAFETY: dummy aligned pointers are stored only to test debug_asserts; never dereferenced.
    unsafe { slot.arm_leaf(leaf, consts, false, true, false) };
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            // SAFETY: expected to panic in debug_assert before storing; never called.
            slot.arm_direct_entry(entry)
        }))
        .is_err(),
        "a framed leaf is never called directly"
    );
    slot.clear_leaf();
    // SAFETY: dummy aligned pointers are stored only to test debug_asserts; never dereferenced.
    unsafe { slot.arm_leaf(leaf, consts, false, false, false) };
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            // SAFETY: expected to panic in debug_assert before storing; never called.
            slot.arm_direct_entry(entry)
        }))
        .is_err(),
        "a memory-ABI leaf is never called directly"
    );
    assert!(slot.direct_entry().is_null());
}

/// Re-arming a slot over a live leaf (only tests do it; the runtime arms
/// after a clear) drops the old leaf's direct entry.
#[test]
fn arming_a_new_leaf_drops_the_old_leafs_direct_entry() {
    let slot = SpecSlot::at_epoch(1);
    let leaf = 0x7f00_0000_1000usize as *const CompiledLeaf;
    let other = 0x7f00_0000_5000usize as *const CompiledLeaf;
    let consts = 0x7f00_0000_2000usize as *const Value;
    // SAFETY: dummy aligned pointers are stored only to verify state transitions; never dereferenced.
    unsafe {
        slot.arm_leaf(leaf, consts, false, false, true);
        slot.arm_direct_entry(0x7f00_0000_3000usize as *const u8);
        slot.arm_leaf(other, consts, false, false, true);
    }
    assert!(slot.direct_entry().is_null());
    assert_eq!(slot.leaf_ptr(), other);
}

/// JIT B4: arming raw leaf/code pointers into a `SpecSlot` or consuming a
/// slot's armed leaf pointer in `arm_shaped_direct_entry` or
/// `arm_direct_entry_if_eligible` must require `unsafe`.
#[test]
#[deny(unused_unsafe)]
fn spec_slot_arming_requires_unsafe() {
    #[deny(unused_unsafe)]
    fn assert_arm_direct_entry_if_eligible_is_unsafe(slot: &SpecSlot, leaf: &CompiledLeaf) {
        if false {
            // SAFETY: dead branch purely asserting `arm_direct_entry_if_eligible` requires `unsafe`.
            unsafe {
                arm_direct_entry_if_eligible(slot, leaf, 0);
            }
        }
    }
    let _ = assert_arm_direct_entry_if_eligible_is_unsafe;

    let slot = SpecSlot::at_epoch(1);
    // SAFETY: null pointers are never dereferenced; test verifies the unsafe signature.
    unsafe {
        slot.arm_leaf(std::ptr::null(), std::ptr::null(), false, false, true);
    }
    // SAFETY: null pointers are never dereferenced; test verifies the unsafe signature.
    unsafe {
        slot.arm_source(std::ptr::null(), std::ptr::null(), 1);
    }
    // SAFETY: `slot` holds a null leaf pointer so `arm_shaped_direct_entry` returns early.
    unsafe {
        arm_shaped_direct_entry(&slot, super::super::direct_call::CalleeShape::exact(0), 0);
    }
    let leaf = 0x7f00_0000_1000usize as *const CompiledLeaf;
    let consts = 0x7f00_0000_2000usize as *const Value;
    let entry = 0x7f00_0000_3000usize as *const u8;
    // SAFETY: dummy aligned pointers are stored only to verify the unsafe API
    // and cleared immediately before `slot` drops; never dereferenced or called.
    unsafe {
        slot.arm_leaf(leaf, consts, false, false, true);
    }
    // SAFETY: dummy aligned entry pointer is stored only to verify the unsafe API
    // and cleared immediately before `slot` drops; never called.
    unsafe {
        slot.arm_direct_entry(entry);
    }
    slot.clear_leaf();
}
