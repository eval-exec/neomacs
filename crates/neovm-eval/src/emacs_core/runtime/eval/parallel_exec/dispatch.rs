//! The cold parallel dispatch tables of E4-DESIGN §3.1.
//!
//! The E1 source scanner generates one dense [`DispatchSlot`] per entry
//! (indexed by the E1 registration index) plus exhaustive opcode and leaf
//! projections. Each slot carries the executor arm and the green-guard
//! fast-path re-entry axis, folded into the same table so there is exactly
//! one classification source. A miss or an unadmitted entry is
//! [`ParallelArm::World(WorldSplit::Escape)`] by construction; the functions
//! here are the dormant E4 accessors over that data.

use crate::emacs_core::bytecode::{ByteCodeFunction, Op};
use crate::emacs_core::subr::effect_catalog::{
    inventory, leaf_dispatch_slot, opcode_dispatch_slot, primitive_dispatch,
};
use crate::emacs_core::subr::effect_schema::{
    DispatchSlot, FastPathReentry, ParallelArm, PlainVarAccess, SealedAuthority, WorldSplit,
};
use crate::emacs_core::subr::leaf::LeafId;

#[allow(unused_imports)] // Stage 1 proves arms through this re-export.
pub(crate) use crate::emacs_core::subr::effect_schema::{DispatchShapeError, dispatch_arm};

/// The decoded instructions of BC when they are ready to read: a lazy GNU
/// function's published decode, or an eager function's ops. Never initializes
/// a cold lazy decode cell; `None` when the lazy cell is not decoded yet, so
/// the caller escapes instead of decoding between tickets.
pub(crate) fn ready_bytecode_ops(bc: &ByteCodeFunction) -> Option<&[Op]> {
    match bc.lazy_gnu_code() {
        Some(lazy) => lazy.decoded_ready().map(|decoded| decoded.ops().as_slice()),
        None => Some(bc.ops().as_slice()),
    }
}

/// The dispatch row of the entry with the given E1 registration index.
/// Out-of-range indexes are `None`; every real entry (including every future
/// registration) has the conservative World escape row.
#[allow(dead_code)] // E4-S0 is dormant; stage 1's executor consumes it.
pub(crate) fn primitive_slot(index: usize) -> Option<DispatchSlot> {
    primitive_dispatch(index)
}

/// The dispatch row of one bytecode opcode, from the generated exhaustive
/// match over the real `Op` enum.
#[allow(dead_code)] // E4-S0 is dormant; stage 1's parallel VM consumes it.
pub(crate) fn opcode_slot(op: &Op) -> DispatchSlot {
    opcode_dispatch_slot(op)
}

/// The dispatch row of one leaf registry entry, from the generated
/// exhaustive match over the real `LeafId` enum.
#[allow(dead_code)] // E4-S0 is dormant; stage 1's executor consumes it.
pub(crate) fn leaf_slot(entry: LeafId) -> DispatchSlot {
    leaf_dispatch_slot(entry)
}

/// The row of the primitive NAME registered in the catalog, for cold
/// resolution paths and tests. A name that is not an E1 Primitive row is
/// absent; callers must treat absence exactly like a World escape.
#[allow(dead_code)] // E4-S0 is dormant; stage 1's cold resolution consumes it.
pub(crate) fn primitive_slot_by_name(name: &str) -> Option<DispatchSlot> {
    use crate::emacs_core::subr::effect_schema::CatalogKind;
    inventory()
        .iter()
        .position(|entry| entry.kind == CatalogKind::Primitive && entry.name == name)
        .and_then(primitive_slot)
}

/// Context in which [`admits_owner_slot`] evaluates a [`DispatchSlot`]
/// (PARALLEL-IN-HOSTED-r6 §7 A4).
///
/// Primitives such as `*`, `/`, `logand`, and `ash` carry
/// `ParallelArm::World(WorldSplit::Arith(_))` slots in `effect_inventory.inc`;
/// admitting `World(Arith)` for bytecode opcodes MUST NOT admit those
/// primitives via direct `Call`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdmissionContext {
    Opcode,
    Primitive,
}

/// The single canonical owner-local admission predicate shared by the
/// parallel owner's engine (the serial VM's `owner_mode.rs`), the
/// tree-walker and `nmjit` (PARALLEL-IN-HOSTED-r6 §2.1, §7 A3, §7 A4).
///
/// - `ParallelArm::Scalar`: admitted in both contexts.
/// - `ParallelArm::Sealed(ConsFieldRead)`: admitted in both contexts (A1/A3:
///   backed by `Acquire` atomic cons loads paired with `Release` writers).
/// - `ParallelArm::Sealed(HeaderWord)`: admitted for primitives (the 18
///   audited immutable type-tag/header predicates; `multibyte-string-p` is
///   `World` per A2).
/// - `ParallelArm::World(Arith(_) | Return(_))`: admitted for bytecode
///   opcodes only (`AdmissionContext::Opcode`); arithmetic primitives stay
///   gated through `IntKernel` / ticketed dispatch (A4).
/// - `ParallelArm::Sealed(ConsAllocation)`: admitted for the `Cons`/`List`
///   opcodes only (ALLOCATION A3, policy generation 3). The serial VM bumps
///   from the owner's book. The `cons`/`list` primitives reached through a
///   call stay ticketed (A3b).
/// - `ParallelArm::World(PlainVar(Ref | Bind | Unbind))`: admitted for the
///   `VarRef` opcode (PVM step 5a) and the `VarBind` and `Unbind` opcodes
///   (PVM step 5b), on the further condition the body's admission checks
///   (`owner_ports::body_verdict`): each `varref` and `varbind` names a
///   variable the published shape table admits for it. `PlainVar(Set)` is
///   refused: no `setq` runs owner-locally yet, so such a body runs whole
///   under one ticket per call (policy generation 6). No primitive has this
///   arm; the Primitive context refuses it all the same.
/// - Every other `Sealed(_)` (`ConsFieldWrite`, `HashRead`,
///   `CanonicalSymbol`) and `World(Escape)` is refused, so an owner never
///   stores into an existing object owner-locally.
pub(crate) const fn admits_owner_slot(slot: DispatchSlot, ctx: AdmissionContext) -> bool {
    match (slot.arm, ctx) {
        (ParallelArm::Scalar, _) => true,
        (ParallelArm::Sealed(SealedAuthority::ConsFieldRead), _) => true,
        (ParallelArm::Sealed(SealedAuthority::HeaderWord), AdmissionContext::Primitive) => true,
        (ParallelArm::Sealed(SealedAuthority::HeaderWord), AdmissionContext::Opcode) => false,
        (ParallelArm::Sealed(SealedAuthority::ConsAllocation), AdmissionContext::Opcode) => true,
        (ParallelArm::Sealed(SealedAuthority::ConsAllocation), AdmissionContext::Primitive) => {
            false
        }
        (
            ParallelArm::Sealed(
                SealedAuthority::ConsFieldWrite
                | SealedAuthority::HashRead
                | SealedAuthority::CanonicalSymbol,
            ),
            _,
        ) => false,
        (
            ParallelArm::World(WorldSplit::Arith(_) | WorldSplit::Return(_)),
            AdmissionContext::Opcode,
        ) => true,
        (
            ParallelArm::World(WorldSplit::Arith(_) | WorldSplit::Return(_)),
            AdmissionContext::Primitive,
        ) => false,
        (
            ParallelArm::World(WorldSplit::PlainVar(
                PlainVarAccess::Ref | PlainVarAccess::Bind | PlainVarAccess::Unbind,
            )),
            AdmissionContext::Opcode,
        ) => true,
        (
            ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Set)),
            AdmissionContext::Opcode,
        ) => false,
        (ParallelArm::World(WorldSplit::PlainVar(_)), AdmissionContext::Primitive) => false,
        (ParallelArm::World(WorldSplit::Escape), _) => false,
    }
}

/// The re-entry axis of the generated table, exposed for the E4 escape
/// accounting (a `CannotReenter` site never needs a return-side revalidation).
#[allow(dead_code)] // E4-S0 is dormant; stage 1's executor consumes it.
pub(crate) const fn fast_path_reentry(slot: DispatchSlot) -> FastPathReentry {
    slot.reentry
}
