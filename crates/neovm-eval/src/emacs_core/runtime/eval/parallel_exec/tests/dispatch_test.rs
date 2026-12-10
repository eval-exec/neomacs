//! E4-S0 generated dispatch-table tests: one row per entry, typed splits,
//! and the folded green-guard re-entry axis.

use super::dispatch::*;
use crate::emacs_core::bytecode::Op;
use crate::emacs_core::bytecode::arith_kind::ArithGenericKind;
use crate::emacs_core::subr::effect_catalog::inventory;
use crate::emacs_core::subr::effect_schema::{
    ArithOperands, CatalogKind, FastPathReentry, INLINED_NATIVE_OPS, ParallelArm, PlainVarAccess,
    ReturnDisposition, SealedAuthority, WorldSplit,
};
use crate::emacs_core::subr::leaf::LeafId;
use neovm_value::intern::NIL_SYM_ID;

#[test]
fn generated_dispatch_is_dense_and_equals_the_catalog_projection() {
    let entries = inventory();
    // Five post-P3 World clipboard primitives (w32-set/get-clipboard-data,
    // w32-selection-exists-p, w32-selection-targets, w32--get-clipboard-data-media).
    assert_eq!(entries.len(), 1_738);
    for (index, entry) in entries.iter().enumerate() {
        let slot = primitive_slot(index).expect("dense row");
        assert_eq!(
            slot.arm,
            dispatch_arm(entry.class, entry.variant).expect("valid class/variant pair"),
            "arm row {} ({:?})",
            entry.name,
            entry.kind
        );
        let call_free =
            entry.kind == CatalogKind::Primitive && INLINED_NATIVE_OPS.contains(&entry.name);
        assert_eq!(
            slot.reentry,
            if call_free {
                FastPathReentry::CannotReenter
            } else {
                FastPathReentry::MayReenter
            },
            "reentry row {} ({:?})",
            entry.name,
            entry.kind
        );
    }
    assert!(primitive_slot(entries.len()).is_none());
}

#[test]
fn opcode_sites_carry_the_typed_split_and_escape_arms() {
    assert_eq!(
        opcode_slot(&Op::Car).arm,
        ParallelArm::Sealed(SealedAuthority::ConsFieldRead)
    );
    assert_eq!(
        opcode_slot(&Op::Cons).arm,
        ParallelArm::Sealed(SealedAuthority::ConsAllocation)
    );
    assert_eq!(
        opcode_slot(&Op::Return).arm,
        ParallelArm::World(WorldSplit::Return(ReturnDisposition::OwnerLocal))
    );
    assert_eq!(
        opcode_slot(&Op::VarRef(0)).arm,
        ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Ref))
    );
    assert_eq!(
        opcode_slot(&Op::Add1).arm,
        ParallelArm::World(WorldSplit::Arith(ArithOperands::Numeric))
    );
    assert_eq!(
        opcode_slot(&Op::TrapOutOfRangeConstant(0)).arm,
        ParallelArm::Scalar
    );
    // A World opcode with no typed split keeps the conservative escape.
    assert_eq!(
        opcode_slot(&Op::Call(0)).arm,
        ParallelArm::World(WorldSplit::Escape)
    );
}

#[test]
fn leaf_sites_carry_their_authority() {
    assert_eq!(
        leaf_slot(LeafId::Gethash).arm,
        ParallelArm::Sealed(SealedAuthority::HashRead)
    );
    assert_eq!(
        leaf_slot(LeafId::Keywordp).arm,
        ParallelArm::Sealed(SealedAuthority::CanonicalSymbol)
    );
    assert_eq!(
        leaf_slot(LeafId::Nthcdr).arm,
        ParallelArm::World(WorldSplit::Escape)
    );
}

#[test]
fn reentry_axis_is_folded_into_the_same_generated_rows() {
    for name in INLINED_NATIVE_OPS {
        let slot = primitive_slot_by_name(name)
            .unwrap_or_else(|| panic!("{name} is a registered primitive"));
        assert_eq!(slot.reentry, FastPathReentry::CannotReenter, "{name}");
    }
    for name in ["car", "cons", "sleep-for", "thread-yield", "ash"] {
        let slot = primitive_slot_by_name(name)
            .unwrap_or_else(|| panic!("{name} is a registered primitive"));
        assert_eq!(slot.reentry, FastPathReentry::MayReenter, "{name}");
    }
    assert!(primitive_slot_by_name("no-such-primitive-exists").is_none());
    assert_eq!(
        fast_path_reentry(primitive_slot_by_name("mod").expect("mod")),
        FastPathReentry::CannotReenter
    );
}

#[test]
fn owner_local_admission_is_typed() {
    // Opcodes (A3 + A4, ALLOCATION A3, PVM step 5a): Scalar, ConsFieldRead,
    // ConsAllocation, Arith, Return, and PlainVar are admitted;
    // ConsFieldWrite and Escape are refused.
    assert!(admits_owner_slot(
        opcode_slot(&Op::Car),
        AdmissionContext::Opcode
    ));
    assert!(admits_owner_slot(
        opcode_slot(&Op::Cdr),
        AdmissionContext::Opcode
    ));
    assert!(admits_owner_slot(
        opcode_slot(&Op::CarSafe),
        AdmissionContext::Opcode
    ));
    assert!(admits_owner_slot(
        opcode_slot(&Op::CdrSafe),
        AdmissionContext::Opcode
    ));
    assert!(admits_owner_slot(
        opcode_slot(&Op::Add1),
        AdmissionContext::Opcode
    ));
    assert!(admits_owner_slot(
        opcode_slot(&Op::Return),
        AdmissionContext::Opcode
    ));
    assert!(!admits_owner_slot(
        opcode_slot(&Op::Setcar),
        AdmissionContext::Opcode
    ));
    assert!(admits_owner_slot(
        opcode_slot(&Op::Cons),
        AdmissionContext::Opcode
    ));
    assert!(admits_owner_slot(
        opcode_slot(&Op::List(3)),
        AdmissionContext::Opcode
    ));
    // The `cons` primitive reached through a call stays ticketed (A3b).
    assert!(!admits_owner_slot(
        primitive_slot_by_name("cons").expect("cons"),
        AdmissionContext::Primitive
    ));
    // PVM steps 5a and 5b (policy generation 6): `VarRef`, `VarBind` and
    // `Unbind` are admitted (the body's admission further requires each
    // `varref` and `varbind` variable to be one the shape table admits for
    // it, `owner_ports::body_verdict`); `VarSet` is refused, so a body with
    // one runs whole under one ticket per call.
    for (op, admitted) in [
        (Op::VarRef(0), true),
        (Op::VarSet(0), false),
        (Op::VarBind(0), true),
        (Op::Unbind(1), true),
    ] {
        assert_eq!(
            admits_owner_slot(opcode_slot(&op), AdmissionContext::Opcode),
            admitted,
            "{op:?}"
        );
        // The Primitive context refuses the arm (no primitive carries it).
        assert!(
            !admits_owner_slot(opcode_slot(&op), AdmissionContext::Primitive),
            "{op:?}"
        );
    }
    assert!(!admits_owner_slot(
        opcode_slot(&Op::Call(0)),
        AdmissionContext::Opcode
    ));

    // Primitives (A2 + A4): Scalar, HeaderWord (18 immutable predicates), and
    // ConsFieldRead are admitted; World(Arith) primitives (`*`, `/`, `logand`,
    // `ash`), `multibyte-string-p` (A2), and `World(Escape)` are refused.
    assert!(admits_owner_slot(
        primitive_slot_by_name("car").expect("car"),
        AdmissionContext::Primitive
    ));
    assert!(admits_owner_slot(
        primitive_slot_by_name("vectorp").expect("vectorp"),
        AdmissionContext::Primitive
    ));
    for arith_prim in ["*", "/", "logand", "ash"] {
        assert!(
            !admits_owner_slot(
                primitive_slot_by_name(arith_prim).expect(arith_prim),
                AdmissionContext::Primitive
            ),
            "A4: World(Arith) primitive `{arith_prim}` must NOT be admitted via AdmissionContext::Primitive"
        );
    }
    assert!(
        !admits_owner_slot(
            primitive_slot_by_name("multibyte-string-p").expect("multibyte-string-p"),
            AdmissionContext::Primitive
        ),
        "A2: multibyte-string-p must be World, not admitted"
    );
    assert!(!admits_owner_slot(
        primitive_slot_by_name("sleep-for").expect("sleep-for"),
        AdmissionContext::Primitive
    ));
}

/// Every `Op` variant with one concrete payload, from two lists.
///
/// The lists feed an exhaustive `match` on `Op` with no wildcard arm, so an
/// `Op` variant without a row here fails the test build; the same lists
/// yield the samples the rows below run.
macro_rules! op_samples {
    (
        unit { $($unit:ident),* $(,)? }
        tuple { $($tuple:ident ($($payload:expr),*)),* $(,)? }
    ) => {
        // Exhaustive by construction: one arm per listed variant, no `_`.
        fn every_variant_is_listed(op: &Op) -> bool {
            match op {
                $(Op::$unit => true,)*
                $(Op::$tuple { .. } => true,)*
            }
        }

        fn op_samples() -> Vec<(&'static str, Op)> {
            vec![
                $((stringify!($unit), Op::$unit),)*
                $((stringify!($tuple), Op::$tuple($($payload),*))),*
            ]
        }
    };
}

op_samples! {
    unit {
        Nil,
        True,
        Pop,
        Dup,
        Switch,
        Return,
        Add,
        Sub,
        Mul,
        Div,
        Rem,
        Add1,
        Sub1,
        Negate,
        Eqlsign,
        Gtr,
        Lss,
        Leq,
        Geq,
        Max,
        Min,
        Car,
        Cdr,
        Cons,
        Length,
        Nth,
        Nthcdr,
        Setcar,
        Setcdr,
        CarSafe,
        CdrSafe,
        Elt,
        Nconc,
        Nreverse,
        Member,
        Memq,
        Assq,
        Symbolp,
        Consp,
        Stringp,
        Listp,
        Integerp,
        Numberp,
        Null,
        Not,
        Eq,
        Equal,
        Substring,
        StringEqual,
        StringLessp,
        Aref,
        Aset,
        SymbolValue,
        SymbolFunction,
        Set,
        Fset,
        Get,
        Put,
        PopHandler,
        UnwindProtectPop,
        Throw,
        SaveCurrentBuffer,
        SaveExcursion,
        SaveRestriction,
        SaveWindowExcursion,
    }
    tuple {
        Constant(0u16),
        TrapOutOfRangeConstant(0u16),
        StackRef(1u16),
        StackSet(1u16),
        DiscardN(2u8),
        VarRef(0u16),
        VarSet(0u16),
        VarBind(0u16),
        Unbind(1u16),
        Call(2u16),
        Apply(2u16),
        Goto(3u32),
        GotoIfNil(3u32),
        GotoIfNotNil(3u32),
        GotoIfNilElsePop(3u32),
        GotoIfNotNilElsePop(3u32),
        List(2u16),
        Concat(2u16),
        PushConditionCase(3u32),
        PushConditionCaseRaw(3u32),
        PushCatch(3u32),
        MakeClosure(0u16),
        CallBuiltin(0u16, 2u8),
        CallBuiltinSym(NIL_SYM_ID, 2u8),
    }
}

/// PVM step 5b's static half (`owner_ports::static_ops`): an `unbind` in an
/// admitted body pops only owner-local `let`s because, among the opcodes the
/// owner-local set admits, `VarBind` is the only one that pushes a specpdl
/// entry. GNU's other specpdl pushers in byte-code (`Bunwind_protect`,
/// `Bsave_excursion`, `Bsave_current_buffer`, `Bsave_restriction`,
/// `Bsave_window_excursion`; `bytecode.c`) stay World escapes, and so do
/// the handler pushes.
#[test]
fn p5b_varbind_is_the_only_owner_local_opcode_that_pushes_a_specpdl_entry() {
    for op in [
        Op::UnwindProtectPop,
        Op::SaveCurrentBuffer,
        Op::SaveExcursion,
        Op::SaveRestriction,
        Op::SaveWindowExcursion,
        Op::PushCatch(0),
        Op::PushConditionCase(0),
        Op::PushConditionCaseRaw(0),
    ] {
        assert!(
            !admits_owner_slot(opcode_slot(&op), AdmissionContext::Opcode),
            "{op:?} pushes a specpdl entry or a handler and must stay a World escape"
        );
    }
    assert!(admits_owner_slot(
        opcode_slot(&Op::VarBind(0)),
        AdmissionContext::Opcode
    ));
}

/// The opcode dispatch table, the catalog inventory and the owner-local
/// admission agree on every opcode (ported from the deleted VmExec suite,
/// whose stepper dispatched on these rows; the serial owner admits by the
/// same `admits_owner_slot`).
#[test]
fn the_opcode_dispatch_table_and_the_inventory_agree_on_all_89_opcodes() {
    let (mut scalar, mut sealed, mut escape) = (0, 0, 0);
    let (mut plain_var, mut ret, mut arith) = (0, 0, 0);
    let mut authorities = Vec::new();
    for (name, op) in op_samples() {
        assert!(every_variant_is_listed(&op), "{name}: listed");
        let slot = opcode_slot(&op);
        // The Arith arm is exactly the fifteen kinds.
        assert_eq!(
            ArithGenericKind::from_op(&op).is_some(),
            matches!(slot.arm, ParallelArm::World(WorldSplit::Arith(_))),
            "{name}: the Arith arm is exactly the kinds"
        );
        // The PlainVar arm is exactly the four variable opcodes (V2).
        assert_eq!(
            matches!(
                op,
                Op::VarRef(_) | Op::VarSet(_) | Op::VarBind(_) | Op::Unbind(_)
            ),
            matches!(slot.arm, ParallelArm::World(WorldSplit::PlainVar(_))),
            "{name}: the PlainVar arm is exactly the variable opcodes"
        );
        match slot.arm {
            ParallelArm::Scalar => scalar += 1,
            ParallelArm::Sealed(authority) => {
                sealed += 1;
                authorities.push((name, authority));
            }
            ParallelArm::World(WorldSplit::Escape) => escape += 1,
            ParallelArm::World(WorldSplit::PlainVar(_)) => plain_var += 1,
            ParallelArm::World(WorldSplit::Return(_)) => ret += 1,
            ParallelArm::World(WorldSplit::Arith(_)) => arith += 1,
        }
        // The unified `admits_owner_slot(..., AdmissionContext::Opcode)` admits
        // Scalar, ConsFieldRead (A1/A3), ConsAllocation (ALLOCATION A3),
        // Arith, Return, and PlainVar(Ref | Bind | Unbind) (PVM steps 5a and
        // 5b), and refuses ConsFieldWrite, `VarSet` and Escape (A4).
        let expected_admitted = matches!(
            slot.arm,
            ParallelArm::Scalar
                | ParallelArm::Sealed(
                    SealedAuthority::ConsFieldRead | SealedAuthority::ConsAllocation
                )
                | ParallelArm::World(
                    WorldSplit::Arith(_)
                        | WorldSplit::Return(_)
                        | WorldSplit::PlainVar(
                            PlainVarAccess::Ref | PlainVarAccess::Bind | PlainVarAccess::Unbind
                        )
                )
        );
        assert_eq!(
            admits_owner_slot(slot, AdmissionContext::Opcode),
            expected_admitted,
            "{name}: admits_owner_slot(Opcode)"
        );
    }
    assert_eq!(
        (scalar, sealed, escape, plain_var, ret, arith),
        (19, 8, 42, 4, 1, 15),
        "inventory partition"
    );
    let count = |authority| {
        authorities
            .iter()
            .filter(|(_, seen)| *seen == authority)
            .count()
    };
    assert_eq!(count(SealedAuthority::ConsFieldRead), 4);
    assert_eq!(count(SealedAuthority::ConsAllocation), 2);
    assert_eq!(count(SealedAuthority::ConsFieldWrite), 2);
    assert_eq!(op_samples().len(), 89, "one sample per Op variant");
}
