//! The arithmetic opcodes' generic slow arm, named.
//!
//! GNU's `Bplus`, `Bdiff`, `Bmult`, `Bgtr` and friends call `Fplus (2, &TOP)`,
//! `arithcompare` and so on directly when their operands are not both
//! fixnums (`src/bytecode.c:1267-1373`): no funcall, no backtrace frame. The
//! interpreter's opcode arms and the JIT's generic fallback
//! (`neovm_jit_arith_generic`) share that slow arm; this enum is the one
//! name for which builtin it calls and with how many operands.
//!
//! THE DISCRIMINANTS ARE AN ABI: generated code bakes `kind as i64` into
//! every generic arithmetic site as an immediate (`lower_generic_arith_site`)
//! and AOT artifacts carry those immediates. Renumbering a kind requires
//! bumping `ABI_TAG_VERSION` (`jit/aot.rs`); `tests/arith_kind.rs` pins
//! every value.

use super::opcode::Op;
use crate::emacs_core::builtins::{IntegerBinaryOp, IntegerOp, IntegerUnaryOp, NumCmp};

/// One arithmetic opcode's generic slow arm (see the module doc).
#[repr(i64)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, num_enum::TryFromPrimitive)]
// No strum::EnumIter: its derived iterator type is crate-private, which is
// E0446 once this enum is published, and gating the derive would make the
// test-support feature non-additive (peer C-W1). The inherent `iter` below
// yields the same dense discriminant order in every build that needs it.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum ArithGenericKind {
    /// `Bplus` → `+`
    Add = 0,
    /// `Bdiff` → `-`
    Sub = 1,
    /// `Bmult` → `*`
    Mul = 2,
    /// `Bquo` → `/`
    Div = 3,
    /// `Brem` → `%`
    Rem = 4,
    /// `Bmax` → `max`
    Max = 5,
    /// `Bmin` → `min`
    Min = 6,
    /// `Beqlsign` → `=`
    NumEq = 7,
    /// `Blss` → `<`
    Lt = 8,
    /// `Bgtr` → `>`
    Gt = 9,
    /// `Bleq` → `<=`
    Le = 10,
    /// `Bgeq` → `>=`
    Ge = 11,
    /// `Badd1` → `1+`
    Add1 = 12,
    /// `Bsub1` → `1-`
    Sub1 = 13,
    /// `Bnegate` → `-` with one operand
    Negate = 14,
}

impl ArithGenericKind {
    /// Every kind in discriminant order. There is no strum iterator: its
    /// derived type is crate-private and cannot exist beside a published
    /// enum, and gating the derive would make the test-support feature
    /// non-additive (peer C-W1). Test builds iterate through this;
    /// production does not need the iterator.
    #[cfg(any(test, feature = "test-support"))]
    pub fn iter() -> impl Iterator<Item = Self> {
        (0i64..).map_while(|raw| Self::try_from(raw).ok())
    }

    /// The kind of an arithmetic opcode with a generic fallback, `None` for
    /// any other opcode.
    #[inline]
    #[doc(hidden)]
    pub fn from_op(op: &Op) -> Option<Self> {
        Some(match op {
            Op::Add => Self::Add,
            Op::Sub => Self::Sub,
            Op::Mul => Self::Mul,
            Op::Div => Self::Div,
            Op::Rem => Self::Rem,
            Op::Max => Self::Max,
            Op::Min => Self::Min,
            Op::Eqlsign => Self::NumEq,
            Op::Lss => Self::Lt,
            Op::Gtr => Self::Gt,
            Op::Leq => Self::Le,
            Op::Geq => Self::Ge,
            Op::Add1 => Self::Add1,
            Op::Sub1 => Self::Sub1,
            Op::Negate => Self::Negate,
            _ => return None,
        })
    }

    /// The kind generated code passed as `kind as i64`; `None` for a value
    /// no kind has (a corrupted immediate).
    #[inline]
    #[doc(hidden)]
    pub fn from_raw(raw: i64) -> Option<Self> {
        Self::try_from(raw).ok()
    }

    /// Operands the opcode takes off the stack.
    #[inline]
    #[doc(hidden)]
    pub fn arity(self) -> usize {
        match self {
            Self::Add1 | Self::Sub1 | Self::Negate => 1,
            Self::Add
            | Self::Sub
            | Self::Mul
            | Self::Div
            | Self::Rem
            | Self::Max
            | Self::Min
            | Self::NumEq
            | Self::Lt
            | Self::Gt
            | Self::Le
            | Self::Ge => 2,
        }
    }

    /// The direct all-integer answer this kind has, if any
    /// (`Vm::arith_integer_fast`): `+ - *`, the comparisons, `1+` and `1-`.
    /// `/`, `%`, `max`, `min` and one-operand `-` always take the builtin.
    #[inline(always)]
    #[doc(hidden)]
    pub(crate) fn integer_op(self) -> Option<IntegerOp> {
        Some(match self {
            Self::Add => IntegerOp::Binary(IntegerBinaryOp::Add),
            Self::Sub => IntegerOp::Binary(IntegerBinaryOp::Sub),
            Self::Mul => IntegerOp::Binary(IntegerBinaryOp::Mul),
            Self::NumEq => IntegerOp::Binary(IntegerBinaryOp::Compare(NumCmp::Eq)),
            Self::Lt => IntegerOp::Binary(IntegerBinaryOp::Compare(NumCmp::Lt)),
            Self::Gt => IntegerOp::Binary(IntegerBinaryOp::Compare(NumCmp::Gt)),
            Self::Le => IntegerOp::Binary(IntegerBinaryOp::Compare(NumCmp::Le)),
            Self::Ge => IntegerOp::Binary(IntegerBinaryOp::Compare(NumCmp::Ge)),
            Self::Add1 => IntegerOp::Unary(IntegerUnaryOp::Add1),
            Self::Sub1 => IntegerOp::Unary(IntegerUnaryOp::Sub1),
            Self::Div | Self::Rem | Self::Max | Self::Min | Self::Negate => return None,
        })
    }
}

#[cfg(test)]
#[path = "tests/arith_kind_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/arith_kind_decode.rs"]
mod decode_tests;
