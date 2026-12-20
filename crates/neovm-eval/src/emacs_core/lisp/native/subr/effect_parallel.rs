//! P8/E4-T: the typed P3 parallel classes of the E1 cold catalog.
//!
//! DORMANT: there is no executor and no runtime consumer. The source
//! scanner validates these declarations against the scanned registrations and
//! emits the dense cold admission table into `effect_inventory.inc`; the
//! architecture gate and catalog tests read them. Aliases are absent by
//! construction: they inherit the resolved target's class exactly as in P3.

use super::effect_schema::{
    ArithOperands, CatalogKind, DispatchShapeError, INLINED_NATIVE_OPS, ParallelArm, ParallelClass,
    ParallelDeclaration, ParallelSchemaError, ParallelVariant, PlainVarAccess, ReturnDisposition,
    SealedAuthority, WorldSplit, dispatch_arm, validate_parallel,
};

const CONS_FIELD_READ: &str = "P3 review: single-object single-word cons-field read; no traversal (classification Car/Cdr/car/cdr).";
const CONS_FIELD_WRITE: &str =
    "P3 review: single-field write with the generational barrier (Setcar/Setcdr/setcar/setcdr).";
const CONS_ALLOCATION: &str =
    "P3 review: fresh unpublished cons cell/chain allocation (Cons/List/cons/list).";
const HASH_READ: &str = "P3 review: sealed-hash authority read (proof 2, Gethash).";
const CANONICAL_SYMBOL: &str =
    "P3 review: canonical C3 immutable symbol-name read (Keywordp/SymbolName).";
const HEADER_WORD: &str =
    "P3 review: one immutable header/type-tag word (or immutable header fields).";
const SCALAR_TAG: &str = "P3 review: immediate/tag-only word test; no heap dereference.";
const SCALAR_FRAME: &str = "P3 review: frame-local/owner-local stack/pc/constant-pool operation.";
const SCALAR_CONST: &str = "P3 review: compile-time constant; no state is read or written.";
const SCALAR_IDENTITY: &str =
    "P3 review: returns the argument word unchanged; no state is read or written.";
const RETURN_SPLIT: &str = "P3 review addendum Q6: Return is not purely frame-local; the NeedsSlowCleanup arm unwinds specpdl/calls and exits the debugger (bytecode/vm.rs:3952-3975). Owner-local mirrors GNU Breturn (bytecode.c:892-903).";
const PLAIN_VAR_SPLIT: &str = "E4 rev2 required change 1: owner-local through EffectivePlainKey admission; localized/forwarded/trapped symbols escape.";
const ARITH_SPLIT: &str = "E4 rev2 R6: numeric (fixnum/float/bignum) operands run owner-local; a marker operand escapes because a marker position is a buffer read.";
/// Phase 4 slice 2 item 2b: the bitwise and shift integer primitives. Their
/// builtins (lisp/native/builtins/arithmetic.rs `builtin_logand_slice`,
/// `builtin_logior_slice`, `builtin_logxor_slice`, `builtin_lognot`,
/// `builtin_ash_slice`) take a fixnum fast path that allocates nothing and
/// signals nothing: and/or/xor/not of fixnums stay in the fixnum range (the
/// bits above the payload are sign copies and every bitwise op preserves
/// that), and a shift is checked into the range before it is made. A bignum
/// operand, a non-integer, or a shift out of the range is the builtin under a
/// ticket (GMP via `builtin_logop`, `wrong-type-argument integerp`,
/// `overflow-error`), exactly as the numeric split sends a float or a bignum
/// `+` to `Fplus`. The owner runs only the fixnum case (`owner_ports.rs`
/// `IntKernel`); it never calls the builtin itself between tickets.
const INT_LOGOP_SPLIT: &str = "Phase 4 slice 2 item 2b: fixnum operands with a fixnum result run owner-local through the owner's integer kernel; a bignum operand, a non-integer or an out-of-range shift is the builtin under a ticket.";

/// The checked-in canonical classification: 37 Sealed declarations (the
/// other 3 canonical Sealed names are aliases that inherit), 33 Scalar
/// declarations (1 canonical Scalar alias inherits), and 42 typed variants.
#[allow(dead_code)] // Cold E1 catalog; the scanner/tests read it.
pub(crate) const ADMITTED: &[ParallelDeclaration] = &[
    // Cons-field reads: one field of one cons cell (8).
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Car",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldRead),
        variant: None,
        evidence: CONS_FIELD_READ,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "CarSafe",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldRead),
        variant: None,
        evidence: CONS_FIELD_READ,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Cdr",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldRead),
        variant: None,
        evidence: CONS_FIELD_READ,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "CdrSafe",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldRead),
        variant: None,
        evidence: CONS_FIELD_READ,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "car",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldRead),
        variant: None,
        evidence: CONS_FIELD_READ,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "car-safe",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldRead),
        variant: None,
        evidence: CONS_FIELD_READ,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "cdr",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldRead),
        variant: None,
        evidence: CONS_FIELD_READ,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "cdr-safe",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldRead),
        variant: None,
        evidence: CONS_FIELD_READ,
    },
    // Cons-field writes: one field with the generational barrier (4).
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Setcar",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldWrite),
        variant: None,
        evidence: CONS_FIELD_WRITE,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Setcdr",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldWrite),
        variant: None,
        evidence: CONS_FIELD_WRITE,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "setcar",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldWrite),
        variant: None,
        evidence: CONS_FIELD_WRITE,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "setcdr",
        class: ParallelClass::Sealed(SealedAuthority::ConsFieldWrite),
        variant: None,
        evidence: CONS_FIELD_WRITE,
    },
    // Fresh cons allocation: unpublished until complete (4).
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Cons",
        class: ParallelClass::Sealed(SealedAuthority::ConsAllocation),
        variant: None,
        evidence: CONS_ALLOCATION,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "List",
        class: ParallelClass::Sealed(SealedAuthority::ConsAllocation),
        variant: None,
        evidence: CONS_ALLOCATION,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "cons",
        class: ParallelClass::Sealed(SealedAuthority::ConsAllocation),
        variant: None,
        evidence: CONS_ALLOCATION,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "list",
        class: ParallelClass::Sealed(SealedAuthority::ConsAllocation),
        variant: None,
        evidence: CONS_ALLOCATION,
    },
    // Sealed hash read (1).
    ParallelDeclaration {
        kind: CatalogKind::Leaf,
        name: "Gethash",
        class: ParallelClass::Sealed(SealedAuthority::HashRead),
        variant: None,
        evidence: HASH_READ,
    },
    // Canonical C3 symbol-name read (2).
    ParallelDeclaration {
        kind: CatalogKind::Leaf,
        name: "Keywordp",
        class: ParallelClass::Sealed(SealedAuthority::CanonicalSymbol),
        variant: None,
        evidence: CANONICAL_SYMBOL,
    },
    ParallelDeclaration {
        kind: CatalogKind::Leaf,
        name: "SymbolName",
        class: ParallelClass::Sealed(SealedAuthority::CanonicalSymbol),
        variant: None,
        evidence: CANONICAL_SYMBOL,
    },
    // Immutable header/type-tag reads (18; `multibyte-string-p` is classified
    // `ParallelClass::World` per PARALLEL-IN-HOSTED-r6 §7 A2 because it reads
    // mutable `LispString::size_byte`).
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "arrayp",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "bool-vector-p",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "bufferp",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "byte-code-function-p",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "char-table-p",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "closurep",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "hash-table-p",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "integerp",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "interpreted-function-p",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "markerp",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "module-function-p",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "numberp",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "sequencep",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "subrp",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "symbol-with-pos-p",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "user-ptrp",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "vector-or-char-table-p",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "vectorp",
        class: ParallelClass::Sealed(SealedAuthority::HeaderWord),
        variant: None,
        evidence: HEADER_WORD,
    },
    // Scalar frame/stack/tag operations (19 opcodes).
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Consp",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Constant",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "DiscardN",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Dup",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Goto",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "GotoIfNil",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "GotoIfNilElsePop",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "GotoIfNotNil",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "GotoIfNotNilElsePop",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Listp",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Nil",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Not",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Null",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Pop",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "StackRef",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "StackSet",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Stringp",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "TrapOutOfRangeConstant",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "True",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_FRAME,
    },
    // Scalar tag/constant/identity primitives (14).
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "atom",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "byteorder",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_CONST,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "characterp",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "consp",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "floatp",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "identity",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_IDENTITY,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "libxml-available-p",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_CONST,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "listp",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "native-comp-available-p",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_CONST,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "nlistp",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "null",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "stringp",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_TAG,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "treesit-available-p",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_CONST,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "zlib-available-p",
        class: ParallelClass::Scalar,
        variant: None,
        evidence: SCALAR_CONST,
    },
    // E4 R1 typed split: Return (canonical P3 class stays World).
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Return",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Return(ReturnDisposition::OwnerLocal)),
        evidence: RETURN_SPLIT,
    },
    // E4 R1: Plain variable opcodes, keyed by EffectivePlainKey admission.
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "VarRef",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::PlainVar(PlainVarAccess::Ref)),
        evidence: PLAIN_VAR_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "VarSet",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::PlainVar(PlainVarAccess::Set)),
        evidence: PLAIN_VAR_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "VarBind",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::PlainVar(PlainVarAccess::Bind)),
        evidence: PLAIN_VAR_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Unbind",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::PlainVar(PlainVarAccess::Unbind)),
        evidence: PLAIN_VAR_SPLIT,
    },
    // E4 R6: numeric arithmetic opcodes (peer names Plus/Minus/Mult/Quo = Add/Sub/Mul/Div).
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Add1",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Sub1",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Add",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Sub",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Mul",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Div",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Rem",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Max",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Min",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Negate",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Lss",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Gtr",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Leq",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Geq",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Opcode,
        name: "Eqlsign",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    // E4 R6: numeric arithmetic primitives.
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "+",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "-",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "*",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "/",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "%",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "mod",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "1+",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "1-",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "<",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: ">",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "<=",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: ">=",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "=",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "/=",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "max",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "min",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "abs",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: ARITH_SPLIT,
    },
    // Phase 4 slice 2 item 2b: the pure integer primitives (bitwise, shift).
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "logand",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: INT_LOGOP_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "logior",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: INT_LOGOP_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "logxor",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: INT_LOGOP_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "lognot",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: INT_LOGOP_SPLIT,
    },
    ParallelDeclaration {
        kind: CatalogKind::Primitive,
        name: "ash",
        class: ParallelClass::World,
        variant: Some(ParallelVariant::Arith(ArithOperands::Numeric)),
        evidence: INT_LOGOP_SPLIT,
    },
];

/// The E4 R1 Return designation. The executor chooses NeedsSerialCleanup at
/// runtime from the frame flags; the catalog admits the typed split.
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const RETURN_VARIANT_NAMES: &[(&str, ReturnDisposition)] =
    &[("Return", ReturnDisposition::OwnerLocal)];

/// The E4 R1 Plain variable opcodes and their effective access kind.
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const PLAIN_VAR_VARIANT_NAMES: &[(&str, PlainVarAccess)] = &[
    ("VarRef", PlainVarAccess::Ref),
    ("VarSet", PlainVarAccess::Set),
    ("VarBind", PlainVarAccess::Bind),
    ("Unbind", PlainVarAccess::Unbind),
];

/// The E4 R6 numeric arithmetic set (opcodes and primitives).
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const ARITH_VARIANT_NAMES: &[&str] = &[
    "Add1", "Sub1", "Add", "Sub", "Mul", "Div", "Rem", "Max", "Min", "Negate", "Lss", "Gtr", "Leq",
    "Geq", "Eqlsign", "+", "-", "*", "/", "%", "mod", "1+", "1-", "<", ">", "<=", ">=", "=", "/=",
    "max", "min", "abs", "logand", "logior", "logxor", "lognot", "ash",
];

/// Registrations added to E1 after the canonical P3 survey. They are not
/// P3 names; the World default covers them, and the architecture gate
/// excludes them from the canonical 1,657/41/34 name counts.
/// `w32-shell-execute` is upstream e9a2bc2aae's `world_subr!` that never got
/// an inventory row (RB-1): it is a World/World post-P3 registration exactly
/// like the two neomacs chrome controls.
#[allow(dead_code)] // Read by the architecture gate.
pub(crate) const POST_P3_WORLD_REGISTRATIONS: &[&str] = &[
    "neomacs-set-extra-spacing",
    "neomacs-set-scroll-indicators",
    "w32-shell-execute",
    "w32-set-clipboard-data",
    "w32-get-clipboard-data",
    "w32-selection-exists-p",
    "w32-selection-targets",
    "w32--get-clipboard-data-media",
    "neomacs-selection-get",
    "neomacs-selection-set",
    "neomacs-selection-exists-p",
    "neomacs-selection-owner",
    "Puthash",
    "Remhash",
    "HashTableCount",
    "HashTableP",
    "HashTableTest",
    "HashTableSize",
    "HashTableWeakness",
    "SxhashEq",
    "SxhashEql",
    "SxhashEqual",
    "SxhashEqualIncludingProperties",
];

/// Canonical P3 totals over the 1,718 classified names (18 retired `TierI::*`
/// opcodes removed with `tier_i`).
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const CANONICAL_WORLD_NAMES: usize = 1_644;
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const CANONICAL_SEALED_NAMES: usize = 40;
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const CANONICAL_SCALAR_NAMES: usize = 34;

/// Exact generated-table expectations (all inventory entries and kinds).
#[allow(dead_code)] // Read by the architecture gate.
pub(crate) const EXPECTED_INVENTORY_ENTRIES: usize = 1_753;
#[allow(dead_code)] // Read by the architecture gate.
pub(crate) const EXPECTED_PRIMITIVE_ENTRIES: usize = 1_599;
#[allow(dead_code)] // Read by the architecture gate.
pub(crate) const EXPECTED_OPCODE_ENTRIES: usize = 89;
#[allow(dead_code)] // Read by the architecture gate.
pub(crate) const EXPECTED_LEAF_ENTRIES: usize = 34;
#[allow(dead_code)] // Read by the architecture gate.
pub(crate) const EXPECTED_ALIAS_ENTRIES: usize = 31;

/// Declared-class counts over the generated table: 37 declared Sealed + the
/// 3 Sealed aliases, 33 declared Scalar + the 1 Scalar alias, and the rest
/// World (the 12 dual leaf/opcode entries repeat a classified name).
#[allow(dead_code)] // Read by the architecture gate.
pub(crate) const EXPECTED_SEALED_ENTRIES: usize = 40;
#[allow(dead_code)] // Read by the architecture gate.
pub(crate) const EXPECTED_SCALAR_ENTRIES: usize = 34;
#[allow(dead_code)] // Read by the architecture gate.
pub(crate) const EXPECTED_WORLD_ENTRIES: usize = 1_679;

/// Exact canonical dispatch-arm expectations over the 1,718 names. The
/// canonical P3 class stays World for the typed splits; these counts name the
/// ARM each canonical name resolves to, so a projection or count drift fails
/// the closed-world gate.
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const EXPECTED_WORLD_ESCAPE_NAMES: usize = 1_602;
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const EXPECTED_RETURN_SPLIT_NAMES: usize = 1;
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const EXPECTED_PLAIN_VAR_SPLIT_NAMES: usize = 4;
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const EXPECTED_ARITH_SPLIT_NAMES: usize = 37;
/// The call-free (green-guard) declaration set: every name must resolve to
/// exactly one registered Primitive row.
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const EXPECTED_CANNOT_REENTER_NAMES: usize = 5;

/// Exact declaration and canonical-name expectations.
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const EXPECTED_CANONICAL_NAMES: usize = 1_718;
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const EXPECTED_SEALED_DECLARATIONS: usize = 37;
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const EXPECTED_SCALAR_DECLARATIONS: usize = 33;
#[allow(dead_code)] // Read by the architecture gate and catalog tests.
pub(crate) const EXPECTED_VARIANT_DECLARATIONS: usize = 42;

/// One resolved catalog row as the closed-world gate sees it. The source
/// scanner builds rows over scanned registrations; the catalog tests build
/// them over the checked-in generated table. Both run the same gate.
#[allow(dead_code)] // Cold gate input; the scanner and catalog tests build rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CatalogRow<'name> {
    pub kind: CatalogKind,
    pub name: &'name str,
    pub class: ParallelClass,
    pub variant: Option<ParallelVariant>,
    pub alias_target: Option<&'name str>,
}

#[allow(dead_code)] // Cold gate diagnostics for the scanner and catalog tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ParallelCatalogError<'name> {
    Shape(ParallelSchemaError),
    MissingDeclarationTarget {
        kind: CatalogKind,
        name: &'name str,
    },
    DeclarationMismatch {
        kind: CatalogKind,
        name: &'name str,
    },
    UndeclaredClass {
        kind: CatalogKind,
        name: &'name str,
    },
    AliasInheritance {
        name: &'name str,
    },
    VariantMismatch {
        name: &'name str,
    },
    DispatchShape {
        name: &'name str,
        error: DispatchShapeError,
    },
    ReentryNotPrimitive {
        name: &'name str,
    },
    DuplicateCanonicalName {
        name: &'name str,
    },
    CountMismatch {
        what: &'static str,
        expected: usize,
        found: usize,
    },
}

impl std::fmt::Display for ParallelCatalogError<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shape(error) => write!(formatter, "shape: {error:?}"),
            Self::MissingDeclarationTarget { kind, name } => {
                write!(
                    formatter,
                    "declaration for {kind:?} {name:?} has no registration"
                )
            }
            Self::DeclarationMismatch { kind, name } => write!(
                formatter,
                "generated class for {kind:?} {name:?} disagrees with its declaration"
            ),
            Self::UndeclaredClass { kind, name } => write!(
                formatter,
                "non-World class for {kind:?} {name:?} has no evidence-bearing declaration"
            ),
            Self::AliasInheritance { name } => write!(
                formatter,
                "alias {name:?} does not inherit its resolved target's class"
            ),
            Self::VariantMismatch { name } => {
                write!(
                    formatter,
                    "typed variant for {name:?} is not the designated one"
                )
            }
            Self::DispatchShape { name, error } => {
                write!(
                    formatter,
                    "dispatch arm for {name:?} is malformed: {error:?}"
                )
            }
            Self::ReentryNotPrimitive { name } => write!(
                formatter,
                "call-free name {name:?} has no single registered Primitive row"
            ),
            Self::DuplicateCanonicalName { name } => write!(
                formatter,
                "canonical name {name:?} carries divergent classes across entries"
            ),
            Self::CountMismatch {
                what,
                expected,
                found,
            } => {
                write!(formatter, "{what}: expected {expected}, found {found}")
            }
        }
    }
}

#[allow(dead_code)] // Used by the cold gate below.
fn designated_variant(name: &str) -> Option<ParallelVariant> {
    if let Some((_, disposition)) = RETURN_VARIANT_NAMES
        .iter()
        .find(|(entry, _)| *entry == name)
    {
        return Some(ParallelVariant::Return(*disposition));
    }
    if let Some((_, access)) = PLAIN_VAR_VARIANT_NAMES
        .iter()
        .find(|(entry, _)| *entry == name)
    {
        return Some(ParallelVariant::PlainVar(*access));
    }
    ARITH_VARIANT_NAMES
        .iter()
        .any(|entry| *entry == name)
        .then_some(ParallelVariant::Arith(ArithOperands::Numeric))
}

#[allow(dead_code)] // Used by the cold gate below.
fn count_mismatch<'name>(
    what: &'static str,
    expected: usize,
    found: usize,
) -> Result<(), ParallelCatalogError<'name>> {
    if expected == found {
        Ok(())
    } else {
        Err(ParallelCatalogError::CountMismatch {
            what,
            expected,
            found,
        })
    }
}

/// The closed-world architecture gate. It enforces both directions between
/// the evidence-bearing declarations and one resolved catalog snapshot:
/// every declaration names a live registration and the snapshot carries
/// exactly its class and typed variant; every non-default class carries an
/// evidence-bearing declaration; aliases inherit their resolved primitive
/// target; and the canonical P3 totals and typed variant designations hold
/// exactly. A new `world_subr!` registration therefore stays World until a
/// reviewed declaration (or a `POST_P3_WORLD_REGISTRATIONS` entry) says
/// otherwise, and flipping one Sealed entry to Scalar fails the gate.
#[allow(dead_code)] // Cold architecture gate; tests and the source scanner call it.
pub(crate) fn canonical_parallel_error<'name>(
    rows: &[CatalogRow<'name>],
    declarations: &[ParallelDeclaration],
) -> Result<(), ParallelCatalogError<'name>> {
    if let Err(error) = validate_parallel(declarations) {
        return Err(ParallelCatalogError::Shape(error));
    }

    for declaration in declarations {
        let row = rows
            .iter()
            .find(|row| row.kind == declaration.kind && row.name == declaration.name)
            .ok_or(ParallelCatalogError::MissingDeclarationTarget {
                kind: declaration.kind,
                name: declaration.name,
            })?;
        if row.class != declaration.class || row.variant != declaration.variant {
            return Err(ParallelCatalogError::DeclarationMismatch {
                kind: declaration.kind,
                name: declaration.name,
            });
        }
    }

    for row in rows {
        if row.kind == CatalogKind::Alias {
            let inherited = row
                .alias_target
                .and_then(|target| {
                    rows.iter().find(|candidate| {
                        candidate.kind == CatalogKind::Primitive && candidate.name == target
                    })
                })
                .map(|target| (target.class, target.variant))
                .unwrap_or((ParallelClass::World, None));
            if (row.class, row.variant) != inherited {
                return Err(ParallelCatalogError::AliasInheritance { name: row.name });
            }
            continue;
        }
        if row.class == ParallelClass::World && row.variant.is_none() {
            continue;
        }
        if !declarations
            .iter()
            .any(|declaration| declaration.kind == row.kind && declaration.name == row.name)
        {
            return Err(ParallelCatalogError::UndeclaredClass {
                kind: row.kind,
                name: row.name,
            });
        }
    }

    for row in rows {
        if row.kind == CatalogKind::Alias {
            continue;
        }
        let admitted = match (designated_variant(row.name), row.variant) {
            (Some(expected), Some(actual)) => {
                expected == actual && row.class == ParallelClass::World
            }
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        };
        if !admitted {
            return Err(ParallelCatalogError::VariantMismatch { name: row.name });
        }
    }

    // Every resolved row must project to exactly one executor arm. This is
    // also the generated table's shape: an impossible (class, variant) pair
    // is a typed error here, never a silently chosen arm in the cold data.
    for row in rows {
        dispatch_arm(row.class, row.variant).map_err(|error| {
            ParallelCatalogError::DispatchShape {
                name: row.name,
                error,
            }
        })?;
    }

    let mut canonical: Vec<(&str, ParallelClass, Option<ParallelVariant>)> = Vec::new();
    for row in rows {
        if POST_P3_WORLD_REGISTRATIONS.contains(&row.name) {
            continue;
        }
        match canonical.iter().find(|(name, _, _)| *name == row.name) {
            Some((_, class, variant)) if *class == row.class && *variant == row.variant => {}
            Some(_) => {
                return Err(ParallelCatalogError::DuplicateCanonicalName { name: row.name });
            }
            None => canonical.push((row.name, row.class, row.variant)),
        }
    }
    let mut world_names = 0;
    let mut sealed_names = 0;
    let mut scalar_names = 0;
    for (_, class, _) in &canonical {
        match class {
            ParallelClass::World => world_names += 1,
            ParallelClass::Sealed(_) => sealed_names += 1,
            ParallelClass::Scalar => scalar_names += 1,
        }
    }
    count_mismatch("canonical names", EXPECTED_CANONICAL_NAMES, canonical.len())?;
    count_mismatch("canonical World names", CANONICAL_WORLD_NAMES, world_names)?;
    count_mismatch(
        "canonical Sealed names",
        CANONICAL_SEALED_NAMES,
        sealed_names,
    )?;
    count_mismatch(
        "canonical Scalar names",
        CANONICAL_SCALAR_NAMES,
        scalar_names,
    )?;

    // Canonical dispatch-arm coverage: every one of the 1,727 names resolves
    // to exactly one arm of the generated table.
    let mut scalar_arms = 0;
    let mut sealed_arms = 0;
    let mut world_escape_arms = 0;
    let mut return_split_arms = 0;
    let mut plain_var_split_arms = 0;
    let mut arith_split_arms = 0;
    for (name, class, variant) in &canonical {
        match dispatch_arm(*class, *variant)
            .map_err(|error| ParallelCatalogError::DispatchShape { name: *name, error })?
        {
            ParallelArm::Scalar => scalar_arms += 1,
            ParallelArm::Sealed(_) => sealed_arms += 1,
            ParallelArm::World(WorldSplit::Escape) => world_escape_arms += 1,
            ParallelArm::World(WorldSplit::Return(_)) => return_split_arms += 1,
            ParallelArm::World(WorldSplit::PlainVar(_)) => plain_var_split_arms += 1,
            ParallelArm::World(WorldSplit::Arith(_)) => arith_split_arms += 1,
        }
    }
    count_mismatch("canonical Scalar arms", CANONICAL_SCALAR_NAMES, scalar_arms)?;
    count_mismatch("canonical Sealed arms", CANONICAL_SEALED_NAMES, sealed_arms)?;
    count_mismatch(
        "canonical World escape arms",
        EXPECTED_WORLD_ESCAPE_NAMES,
        world_escape_arms,
    )?;
    count_mismatch(
        "canonical Return-split arms",
        EXPECTED_RETURN_SPLIT_NAMES,
        return_split_arms,
    )?;
    count_mismatch(
        "canonical PlainVar-split arms",
        EXPECTED_PLAIN_VAR_SPLIT_NAMES,
        plain_var_split_arms,
    )?;
    count_mismatch(
        "canonical Arith-split arms",
        EXPECTED_ARITH_SPLIT_NAMES,
        arith_split_arms,
    )?;

    // The green-guard re-entry axis has one source: every declared call-free
    // name must resolve to exactly one registered Primitive row, so no
    // generated dispatch row can carry a classification for nothing.
    let mut cannot_reenter = 0;
    for name in INLINED_NATIVE_OPS {
        let primitives = rows
            .iter()
            .filter(|row| row.kind == CatalogKind::Primitive && row.name == name)
            .count();
        if primitives != 1 {
            return Err(ParallelCatalogError::ReentryNotPrimitive { name });
        }
        cannot_reenter += 1;
    }
    count_mismatch(
        "call-free names",
        EXPECTED_CANNOT_REENTER_NAMES,
        cannot_reenter,
    )?;

    let mut world_entries = 0;
    let mut sealed_entries = 0;
    let mut scalar_entries = 0;
    let mut primitives = 0;
    let mut opcodes = 0;
    let mut leaves = 0;
    let mut aliases = 0;
    for row in rows {
        match row.class {
            ParallelClass::World => world_entries += 1,
            ParallelClass::Sealed(_) => sealed_entries += 1,
            ParallelClass::Scalar => scalar_entries += 1,
        }
        match row.kind {
            CatalogKind::Primitive => primitives += 1,
            CatalogKind::Opcode => opcodes += 1,
            CatalogKind::Leaf => leaves += 1,
            CatalogKind::Alias => aliases += 1,
        }
    }
    count_mismatch("inventory entries", EXPECTED_INVENTORY_ENTRIES, rows.len())?;
    count_mismatch("World entries", EXPECTED_WORLD_ENTRIES, world_entries)?;
    count_mismatch("Sealed entries", EXPECTED_SEALED_ENTRIES, sealed_entries)?;
    count_mismatch("Scalar entries", EXPECTED_SCALAR_ENTRIES, scalar_entries)?;
    count_mismatch("Primitive entries", EXPECTED_PRIMITIVE_ENTRIES, primitives)?;
    count_mismatch("Opcode entries", EXPECTED_OPCODE_ENTRIES, opcodes)?;
    count_mismatch("Leaf entries", EXPECTED_LEAF_ENTRIES, leaves)?;
    count_mismatch("Alias entries", EXPECTED_ALIAS_ENTRIES, aliases)?;

    let mut declared_sealed = 0;
    let mut declared_scalar = 0;
    let mut declared_variants = 0;
    for declaration in declarations {
        match declaration.class {
            ParallelClass::World => {}
            ParallelClass::Sealed(_) => declared_sealed += 1,
            ParallelClass::Scalar => declared_scalar += 1,
        }
        if declaration.variant.is_some() {
            declared_variants += 1;
        }
    }
    count_mismatch(
        "Sealed declarations",
        EXPECTED_SEALED_DECLARATIONS,
        declared_sealed,
    )?;
    count_mismatch(
        "Scalar declarations",
        EXPECTED_SCALAR_DECLARATIONS,
        declared_scalar,
    )?;
    count_mismatch(
        "typed variant declarations",
        EXPECTED_VARIANT_DECLARATIONS,
        declared_variants,
    )?;
    Ok(())
}
