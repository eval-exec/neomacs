//! Bytecode-to-CLIF lowering: fixnum guard/retag helpers, the fixnum/predicate/car-cdr op lowerings, MIR lowering (lower_mir_with_plan) and its runtime-context and deopt emission, the ISA config, and the per-op baseline lowering (lower_simple_op).
//!
//! Moved out of `compile.rs` unchanged; a child module so it keeps the
//! parent's view of its private items (`use super::*`).

use super::boolean::{BoolResultMode, tagged_bool_view};
use super::*;
use crate::emacs_core::jit::feedback::CallSiteFeedbackExt;

#[path = "opt_sink_deopt.rs"]
mod opt_sink_deopt;
pub(crate) use opt_sink_deopt::emit_pending_deopts_with_sink;

#[path = "lowering/array_profile_selected.rs"]
mod array_profile_selected;
pub(crate) use array_profile_selected::lower_simple_op_with_array_profile;

#[path = "lowering/rootwin_census.rs"]
mod rootwin_census;
pub(crate) use rootwin_census::RootWinCounterScope;
use rootwin_census::RootWinCounts;

#[path = "lowering/pure_inline.rs"]
pub(super) mod pure_inline;

#[cfg(test)]
#[path = "tests/rootwin_census_scope.rs"]
mod rootwin_census_scope_tests;

/// Emit a speculation guard.
///
/// If `cond` (an `i8` boolean from `icmp`) is false, branch to the shared deopt
/// block — created lazily on first use; otherwise fall through into a fresh,
/// sealed continuation block. On return, the builder is positioned in the
/// continuation so lowering continues on the success path.
pub(crate) fn emit_guard(fb: &mut FunctionBuilder, deopt: Block, cond: ClifValue) {
    GUARD_COUNT.with(|c| c.set(c.get() + 1));
    // J0 verification harness: force every guard to fail so the deopt path is
    // always taken (see `jit_force_deopt`). A constant-false condition makes
    // `brif` unconditionally branch to `deopt`.
    let cond = if jit_force_deopt() {
        let ty = fb.func.dfg.value_type(cond);
        fb.ins().iconst(ty, 0)
    } else {
        cond
    };
    let cont = fb.create_block();
    fb.ins().brif(cond, cont, &[], deopt, &[]);
    fb.switch_to_block(cont);
    // `cont`'s only predecessor is the guard branch just emitted.
    fb.seal_block(cont);
}

thread_local! {
    /// Guards emitted by the function being lowered (every `emit_guard`,
    /// tag and range alike): the MIR tier's guard census, printed in its
    /// `NEOVM_JIT_DUMP_CLIF` header and asserted by its tests.
    static GUARD_COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// Untags (`mir_as_raw`'s `sshr`) and retags (`retag_fixnum`) emitted by
    /// the function being lowered — the other two halves of what the MIR
    /// tier's unboxing claims, pinned by the same tests as the guards.
    static UNTAG_COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static RETAG_COUNT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Start the guard/untag/retag census for a new function.
pub(crate) fn guards_emitted_reset() {
    GUARD_COUNT.with(|c| c.set(0));
    UNTAG_COUNT.with(|c| c.set(0));
    RETAG_COUNT.with(|c| c.set(0));
    flonum_census_reset();
    super::heap_inline::inline_heap_sites_reset();
}

/// Guards emitted since the last [`guards_emitted_reset`].
pub(crate) fn guards_emitted() -> u32 {
    GUARD_COUNT.with(|c| c.get())
}

/// MIR untags emitted since the last [`guards_emitted_reset`].
pub(crate) fn untags_emitted() -> u32 {
    UNTAG_COUNT.with(|c| c.get())
}

/// Retags emitted since the last [`guards_emitted_reset`].
pub(crate) fn retags_emitted() -> u32 {
    RETAG_COUNT.with(|c| c.get())
}

/// Return the bits of `v` when it is a Cranelift integer constant.
///
/// Since Cranelift 0.134, immediate convenience builders materialize an
/// `iconst` operand instead of preserving a distinct immediate instruction
/// shape. Keep that representation knowledge at this single inspection seam.
pub(crate) fn iconst_bits(fb: &FunctionBuilder, v: ClifValue) -> Option<i64> {
    use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
    let ValueDef::Result(inst, _) = fb.func.dfg.value_def(v) else {
        return None;
    };
    match fb.func.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(imm.bits()),
        _ => None,
    }
}

/// Return `(value, immediate)` for a binary instruction whose right operand is
/// an `iconst`. This is the 0.134 IR shape produced by helpers such as
/// `bor_imm_u` and `ishl_imm_u`.
pub(crate) fn binary_value_and_iconst(
    fb: &FunctionBuilder,
    v: ClifValue,
    expected_opcode: cranelift_codegen::ir::Opcode,
) -> Option<(ClifValue, i64)> {
    use cranelift_codegen::ir::{InstructionData, ValueDef};
    let ValueDef::Result(inst, _) = fb.func.dfg.value_def(v) else {
        return None;
    };
    let InstructionData::Binary { opcode, args } = fb.func.dfg.insts[inst] else {
        return None;
    };
    if opcode != expected_opcode {
        return None;
    }
    Some((args[0], iconst_bits(fb, args[1])?))
}

/// True if `v` is a compile-time fixnum constant — an `iconst` whose immediate
/// already carries the fixnum tag bits. A runtime fixnum guard on such a value
/// is provably unnecessary (it is the same fixnum on every path), so
/// [`guard_fixnum`] can skip it. This is the safe, dataflow-free subset of
/// redundant-guard elimination: constant operands of arithmetic/comparison are
/// pervasive (`(+ i 1)`, `(< i n)`, `(1+ i)`), and a fixnum `iconst` dominates
/// every use, so eliding its guard cannot change any result or deopt.
pub(crate) fn is_fixnum_const(fb: &FunctionBuilder, v: ClifValue) -> bool {
    iconst_bits(fb, v)
        .is_some_and(|bits| (bits & FIXNUM_CHECK_MASK as i64) == FIXNUM_CHECK_VALUE as i64)
}

/// True if `v` is a compile-time constant (`iconst`) whose bits are a NON-HEAP
/// immediate — a fixnum, or a symbol (`nil`/`t`/keywords/interned names are all
/// symbol-tagged). Such a value provably never needs operand-stack GC rooting, so
/// a residual push can be skipped ENTIRELY at compile time — the baseline (no-MIR)
/// analogue of [`LispType::never_needs_gc_root`]. The predicate is exactly the one
/// [`emit_conditional_gc_push`] inlines at run time, so it can never mis-skip a
/// heap value; and heap constants are `iconst`-immune in the baseline anyway (R1a
/// routes them through the reloc load, never a baked pointer). Because the
/// baseline runs Cranelift at `opt_level="none"` (no constant folding), skipping
/// here removes a dead tag-test the optimizer would otherwise leave in.
pub(crate) fn is_nonheap_const(fb: &FunctionBuilder, v: ClifValue) -> bool {
    if let Some(bits) = iconst_bits(fb, v) {
        let bits = bits as usize;
        if (bits & FIXNUM_CHECK_MASK) == FIXNUM_CHECK_VALUE {
            return true;
        }
        if (bits & TAG_MASK) == TAG_SYMBOL {
            // SAFETY: `bits` carries `TAG_SYMBOL` from a compiled Value iconst.
            let val = unsafe { Value::from_bits(bits) };
            return val
                .as_bare_symbol_id()
                .is_some_and(neovm_value::intern::is_canonical_id);
        }
    }
    false
}

/// True if `v` PROVABLY holds the tagged bits of symbol `sym` at this point:
/// an `iconst` of exactly those bits (the JIT bake of a symbol constant, see
/// the `Op::Constant` lowering) or a load of the symbol's slot from the
/// per-leaf reloc vector (the AOT shape — same emission, reloc'd). This is
/// the SSA soundness gate for `Op::Call` speculation: `find_spec_sites`'
/// abstract stack tracking SELECTS the sites, but the spec shim call the
/// lowering emits IGNORES the runtime callee slot in favor of the baked
/// symbol — so the lowering only takes the spec path when this independent
/// proof holds, and any divergence in the tracking degrades to the generic
/// call instead of a wrong-callee mis-speculation. Copies made by
/// `Dup`/`StackRef`/`StackSet` reuse the same SSA value, so straight-line
/// propagation keeps the proof; values that crossed a block boundary are
/// variables (not an iconst/load result) and correctly fail it.
pub(crate) fn callee_is_symbol_const(
    fb: &FunctionBuilder,
    v: ClifValue,
    sym: u32,
    reloc_base: Option<ClifValue>,
    reloc_index: &std::collections::HashMap<usize, u32>,
) -> bool {
    use cranelift_codegen::ir::immediates::Offset32;
    use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
    // SAFETY: round-trip of interned ids stored in JIT lowering descriptors (peer seal N8).
    let expected_bits =
        Value::from_sym_id(unsafe { neovm_value::intern::SymId::from_raw(sym) }).bits();
    let ValueDef::Result(inst, _) = fb.func.dfg.value_def(v) else {
        return false;
    };
    match fb.func.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => imm.bits() == expected_bits as i64,
        InstructionData::Load {
            opcode: Opcode::Load,
            arg,
            offset,
            ..
        } => {
            let Some(base) = reloc_base else {
                return false;
            };
            let Some(&idx) = reloc_index.get(&expected_bits) else {
                return false;
            };
            arg == base && offset == Offset32::new((idx * 8) as i32)
        }
        _ => false,
    }
}

/// The constant `v` provably is -- an `iconst`, or a load of a slot of the
/// heap-constant reloc vector -- as its tagged bits; `None` when `v` is
/// computed. The proof [`callee_is_symbol_const`] makes, for any constant.
pub(crate) fn const_value_bits(
    fb: &FunctionBuilder,
    v: ClifValue,
    reloc_base: Option<ClifValue>,
    reloc_index: &std::collections::HashMap<usize, u32>,
) -> Option<u64> {
    use cranelift_codegen::ir::{InstructionData, Opcode, ValueDef};
    let ValueDef::Result(inst, _) = fb.func.dfg.value_def(v) else {
        return None;
    };
    match fb.func.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(imm.bits() as u64),
        InstructionData::Load {
            opcode: Opcode::Load,
            arg,
            offset,
            ..
        } if Some(arg) == reloc_base => {
            let offset = i64::from(offset);
            reloc_index
                .iter()
                .find(|&(_, &idx)| i64::from(idx) * 8 == offset)
                .map(|(&bits, _)| bits as u64)
        }
        _ => None,
    }
}

/// True if `v` is provably a fixnum at this point — a fixnum constant
/// ([`is_fixnum_const`]) OR the output of [`retag_fixnum`], i.e.
/// `bor_imm(ishl_imm(_, k>=FIXNUM_SHIFT), FIXNUM_CHECK_VALUE)`, whose low tag
/// bits are exactly `0b10`. In either case a fixnum guard on `v` would always
/// pass, so it can be elided. The retag case extends redundant-guard elimination
/// to chained arithmetic WITHIN a block: the range-checked, retagged inner result
/// of `(+ (+ a b) c)` / `(< (1+ i) n)` is re-guarded for nothing. (Sound even if
/// some non-retag op produced the same bit pattern — any value with low bits
/// `0b10` passes the guard. opt_level=none keeps the instruction sequence stable.)
pub(crate) fn is_known_fixnum(fb: &FunctionBuilder, v: ClifValue) -> bool {
    use cranelift_codegen::ir::Opcode;
    if is_fixnum_const(fb, v) {
        return true;
    }
    let Some((shifted, tag)) = binary_value_and_iconst(fb, v, Opcode::Bor) else {
        return false;
    };
    if tag != FIXNUM_CHECK_VALUE as i64 {
        return false;
    }
    // The bor operand must clear the low FIXNUM_SHIFT bits (a left shift by at
    // least FIXNUM_SHIFT), so `v`'s low two bits are exactly the fixnum tag.
    binary_value_and_iconst(fb, shifted, Opcode::Ishl)
        .is_some_and(|(_, shift)| shift >= FIXNUM_SHIFT as i64)
}

/// Guard that `v` is a fixnum (`(v & 0b11) == 0b10`), deopting otherwise.
/// Branch to `deopt` unless `v` is a tagged float.
///
/// The float twin of [`guard_fixnum`], and the reason a float operand no
/// longer has to bail the whole compiled body.
pub(crate) fn guard_float(fb: &mut FunctionBuilder, deopt: Block, v: ClifValue) {
    let tag = fb.ins().band_imm_u(v, TAG_MASK as i64);
    let is_float = fb.ins().icmp_imm_u(
        IntCC::Equal,
        tag,
        neovm_value::tagged::value::TAG_FLOAT as i64,
    );
    let cont = fb.create_block();
    fb.ins().brif(is_float, cont, &[], deopt, &[]);
    fb.switch_to_block(cont);
    fb.seal_block(cont);
}

/// The `f64` payload of a value already proved to be a float.
///
/// Reads at [`FLOAT_VALUE_OFFSET`], the same offset the runtime writes through
/// `FloatObj`, so the two can never drift.
pub(crate) fn unbox_float(fb: &mut FunctionBuilder, v: ClifValue) -> ClifValue {
    let ptr = fb.ins().band_imm_u(v, !(TAG_MASK as i64));
    fb.ins().load(
        types::F64,
        MemFlagsData::trusted(),
        ptr,
        super::jit_layout::heap::FLOAT_VALUE_OFFSET,
    )
}

/// Model-stack slot `k` as an `f64` at a FLOAT site, accepting a fixnum too:
/// a raw slot is a proven fixnum and PROMOTES (GNU promotes a fixnum operand
/// against a float); a tagged slot is tag-tested at run time — fixnum ->
/// untag + promote, float -> unbox, anything else -> deopt. Its own
/// diamond defining ONLY the f64 view: the compare helper below also
/// converts the float to an integer for GNU's tie-break, and that
/// `fcvt_to_sint_sat` would be dead here (~6 x86 instructions per site).
///
/// A flonum is its `f64`, which is always the value's double view (a
/// fixnum tag word's promotion included): no test, no load.
pub(crate) fn stack_as_f64_or_promote(
    fb: &mut FunctionBuilder,
    deopt: Block,
    stack: &[ClifValue],
    reps: &[SlotRep],
    k: usize,
) -> ClifValue {
    match reps[k] {
        SlotRep::RawFixnum => return fb.ins().fcvt_from_sint(types::F64, stack[k]),
        SlotRep::Flonum { f64, .. } => return f64,
        SlotRep::Bool => {
            let tagged = tagged_bool_view(fb, stack[k]);
            return stack_as_f64_or_promote(fb, deopt, &[tagged], &[SlotRep::Tagged], 0);
        }
        SlotRep::Tagged => {}
    }
    let v = stack[k];
    let out = fb.declare_var(types::F64);
    let fix_b = fb.create_block();
    let flt_b = fb.create_block();
    let merge = fb.create_block();
    let is_fix = fixnum_tag_test(fb, v);
    fb.ins().brif(is_fix, fix_b, &[], flt_b, &[]);

    fb.switch_to_block(fix_b);
    fb.seal_block(fix_b);
    let n = sshr_imm_p(fb, v, FIXNUM_SHIFT as i64);
    let promoted = fb.ins().fcvt_from_sint(types::F64, n);
    fb.def_var(out, promoted);
    fb.ins().jump(merge, &[]);

    fb.switch_to_block(flt_b);
    fb.seal_block(flt_b);
    guard_float(fb, deopt, v);
    let unboxed = unbox_float(fb, v);
    fb.def_var(out, unboxed);
    fb.ins().jump(merge, &[]);

    fb.switch_to_block(merge);
    fb.seal_block(merge);
    fb.use_var(out)
}

/// [`stack_as_f64_or_promote`] that ALSO returns an exact integer view of the
/// slot: the fixnum itself when it is one, else the float's value converted
/// with `fcvt_to_sint_sat` (saturating, NaN -> 0, so it is safe to evaluate
/// unconditionally). GNU's `arithcompare` needs it: when a fixnum and a float
/// tie as doubles it re-decides on integers, because promoting a fixnum
/// above 2^53 rounds — `(> 9007199254740993 9007199254740992.0)` is t and
/// `(= most-positive-fixnum (float most-positive-fixnum))` is nil.
///
/// A flonum's double view is its `f64`; its integer view is the float's
/// conversion when the tag word is the float sentinel, else the fixnum the
/// tag word holds (exact, where the `f64` may have rounded).
pub(crate) fn stack_as_f64_and_int(
    fb: &mut FunctionBuilder,
    deopt: Block,
    stack: &[ClifValue],
    reps: &[SlotRep],
    k: usize,
) -> (ClifValue, ClifValue) {
    match reps[k] {
        SlotRep::Bool => {
            let tagged = tagged_bool_view(fb, stack[k]);
            return stack_as_f64_and_int(fb, deopt, &[tagged], &[SlotRep::Tagged], 0);
        }
        SlotRep::RawFixnum => {
            let f = fb.ins().fcvt_from_sint(types::F64, stack[k]);
            return (f, stack[k]);
        }
        SlotRep::Flonum {
            f64,
            kind: FlonumKind::Float,
        } => {
            let i = fb.ins().fcvt_to_sint_sat(types::I64, f64);
            return (f64, i);
        }
        SlotRep::Flonum {
            f64,
            kind: FlonumKind::FloatOrFixnum,
        } => {
            let tag = stack[k];
            let as_int = fb.ins().fcvt_to_sint_sat(types::I64, f64);
            let fixnum = sshr_imm_p(fb, tag, FIXNUM_SHIFT as i64);
            let is_float = icmp_imm_p(fb, IntCC::Equal, tag, UNBOXED_FLOAT_TAG_WORD);
            let i = fb.ins().select(is_float, as_int, fixnum);
            return (f64, i);
        }
        SlotRep::Tagged => {}
    }
    let v = stack[k];
    let out_f = fb.declare_var(types::F64);
    let out_i = fb.declare_var(types::I64);
    let fix_b = fb.create_block();
    let flt_b = fb.create_block();
    let merge = fb.create_block();
    let is_fix = fixnum_tag_test(fb, v);
    fb.ins().brif(is_fix, fix_b, &[], flt_b, &[]);

    fb.switch_to_block(fix_b);
    fb.seal_block(fix_b);
    let n = sshr_imm_p(fb, v, FIXNUM_SHIFT as i64);
    let promoted = fb.ins().fcvt_from_sint(types::F64, n);
    fb.def_var(out_f, promoted);
    fb.def_var(out_i, n);
    fb.ins().jump(merge, &[]);

    fb.switch_to_block(flt_b);
    fb.seal_block(flt_b);
    guard_float(fb, deopt, v);
    let unboxed = unbox_float(fb, v);
    let as_int = fb.ins().fcvt_to_sint_sat(types::I64, unboxed);
    fb.def_var(out_f, unboxed);
    fb.def_var(out_i, as_int);
    fb.ins().jump(merge, &[]);

    fb.switch_to_block(merge);
    fb.seal_block(merge);
    (fb.use_var(out_f), fb.use_var(out_i))
}

/// `(v & FIXNUM_CHECK_MASK) == FIXNUM_CHECK_VALUE` as an i8 condition.
pub(crate) fn fixnum_tag_test(fb: &mut FunctionBuilder, v: ClifValue) -> ClifValue {
    let tag = band_imm_p(fb, v, FIXNUM_CHECK_MASK as i64);
    fb.ins()
        .icmp_imm_u(IntCC::Equal, tag, FIXNUM_CHECK_VALUE as i64)
}

/// The f64 `+ - * /` for a Float site.  `/` returns Cranelift's `fdiv`
/// result unchanged, like GNU's C division: an INVALID op (`0.0/0.0`,
/// `inf/inf`) yields the target's default NaN (negative on x86, positive on
/// arm64) and a NaN INPUT propagates with its own sign, as GNU's
/// `(/ 0.0e+NaN 1)` = `0.0e+NaN` shows.  `builtin_div` follows the same
/// rule.
pub(crate) fn emit_float_arith(
    fb: &mut FunctionBuilder,
    op: &Op,
    fa_val: ClifValue,
    fb_val: ClifValue,
) -> ClifValue {
    match op {
        Op::Add => fb.ins().fadd(fa_val, fb_val),
        Op::Sub => fb.ins().fsub(fa_val, fb_val),
        Op::Mul => fb.ins().fmul(fa_val, fb_val),
        // GNU divides in C; an invalid operation gives the target's default
        // NaN (negative on x86, positive on arm64) and a NaN input keeps its
        // sign.  Cranelift's fdiv has the same target-defined answers, so the
        // result is used untouched (src/data.c Fquo).
        _ => fb.ins().fdiv(fa_val, fb_val),
    }
}

/// Selected Sink's independently proven ready/Float arm. The caller proves
/// normalized numeric operands and Float contagion; this changes no legacy
/// dispatch path and records the same compiler-only result census once.
pub(crate) fn emit_ready_float_result(
    fb: &mut FunctionBuilder,
    op: &Op,
    left: ClifValue,
    right: ClifValue,
) -> ClifValue {
    let result = emit_float_arith(fb, op, left, right);
    flonum_census_note(|c| c.results += 1);
    result
}

/// Run-time "both operands are floats" for model-stack slots `i` and `j`; a
/// raw slot is a proven fixnum, so the test is constant false. Fused like
/// [`both_fixnum_test`]. A flonum is tested on its tag word (the float
/// sentinel passes the float tag test), and a statically-float flonum
/// contributes no test at all.
fn both_float_test(
    fb: &mut FunctionBuilder,
    stack: &[ClifValue],
    reps: &[SlotRep],
    i: usize,
    j: usize,
) -> ClifValue {
    if reps[i] == SlotRep::Bool || reps[j] == SlotRep::Bool {
        return fb.ins().iconst(types::I8, 0);
    }
    if reps[i] == SlotRep::RawFixnum || reps[j] == SlotRep::RawFixnum {
        return fb.ins().iconst(types::I8, 0);
    }
    match (reps[i].is_static_float(), reps[j].is_static_float()) {
        (true, true) => return fb.ins().iconst(types::I8, 1),
        (true, false) => return float_tag_test(fb, stack[j]),
        (false, true) => return float_tag_test(fb, stack[i]),
        (false, false) => {}
    }
    both_tag_test(
        fb,
        stack[i],
        stack[j],
        TAG_MASK as i64,
        neovm_value::tagged::value::TAG_FLOAT as i64,
    )
}

/// Run-time "both operands are fixnums" for model-stack slots `i` and `j`;
/// a raw slot is a proven fixnum and contributes no test. Two tagged slots
/// use ONE fused test, `((a ^ 2) | (b ^ 2)) & 3 == 0`, which lowers to
/// xor/xor/or/test/jz — a `band` of two `icmp` results materialises both
/// through `setcc` first (11 instructions instead of 5).
///
/// A `FloatOrFixnum` flonum is tested on its tag word; a statically-float
/// one never reaches here (its site has no fixnum arm).
fn both_fixnum_test(
    fb: &mut FunctionBuilder,
    stack: &[ClifValue],
    reps: &[SlotRep],
    i: usize,
    j: usize,
) -> ClifValue {
    debug_assert!(!reps[i].is_static_float() && !reps[j].is_static_float());
    if reps[i] == SlotRep::Bool || reps[j] == SlotRep::Bool {
        return fb.ins().iconst(types::I8, 0);
    }
    match (reps[i] == SlotRep::RawFixnum, reps[j] == SlotRep::RawFixnum) {
        (true, true) => fb.ins().iconst(types::I8, 1),
        (true, false) => fixnum_tag_test(fb, stack[j]),
        (false, true) => fixnum_tag_test(fb, stack[i]),
        (false, false) => both_tag_test(
            fb,
            stack[i],
            stack[j],
            FIXNUM_CHECK_MASK as i64,
            FIXNUM_CHECK_VALUE as i64,
        ),
    }
}

/// `(v & 7) == TAG_FLOAT` as an i8 condition.
fn float_tag_test(fb: &mut FunctionBuilder, v: ClifValue) -> ClifValue {
    let tag = band_imm_p(fb, v, TAG_MASK as i64);
    icmp_imm_p(
        fb,
        IntCC::Equal,
        tag,
        neovm_value::tagged::value::TAG_FLOAT as i64,
    )
}

/// Model-stack slot `k` as an `f64` in a float site's both-floats arm: a
/// flonum's `f64`, else the boxed float's payload. (A raw slot makes the
/// arm dead — its test is constant false — and unboxes it anyway, as the
/// arm always has.)
fn float_payload(
    fb: &mut FunctionBuilder,
    stack: &[ClifValue],
    reps: &[SlotRep],
    k: usize,
) -> ClifValue {
    match reps[k] {
        SlotRep::Flonum { f64, .. } => f64,
        SlotRep::Bool => {
            // Its both-floats test is false: retain a semantic tagged word in
            // this unreachable arm instead of treating the flag as a pointer.
            let tagged = tagged_bool_view(fb, stack[k]);
            unbox_float(fb, tagged)
        }
        SlotRep::Tagged | SlotRep::RawFixnum => unbox_float(fb, stack[k]),
    }
}

/// Model-stack slot `k` as an untagged i64 in a float site's both-fixnums
/// arm: a raw slot as is, else the tag word (a `FloatOrFixnum` flonum's
/// included) untagged.
fn fixnum_payload(
    fb: &mut FunctionBuilder,
    stack: &[ClifValue],
    reps: &[SlotRep],
    k: usize,
) -> ClifValue {
    if reps[k] == SlotRep::RawFixnum {
        stack[k]
    } else if reps[k] == SlotRep::Bool {
        let tagged = tagged_bool_view(fb, stack[k]);
        sshr_imm_p(fb, tagged, FIXNUM_SHIFT as i64)
    } else {
        sshr_imm_p(fb, stack[k], FIXNUM_SHIFT as i64)
    }
}

/// `((a ^ tag) | (b ^ tag)) & mask == 0`: both values carry `tag` under
/// `mask`, as one branch-fusable i8 condition.
fn both_tag_test(
    fb: &mut FunctionBuilder,
    a: ClifValue,
    b: ClifValue,
    mask: i64,
    tag: i64,
) -> ClifValue {
    let xa = fb.ins().bxor_imm_u(a, tag);
    let xb = fb.ins().bxor_imm_u(b, tag);
    let either = fb.ins().bor(xa, xb);
    let masked = band_imm_p(fb, either, mask);
    fb.ins().icmp_imm_u(IntCC::Equal, masked, 0)
}

/// Box an `f64` result back into a tagged Lisp float: inline out of the
/// float allocation region when the function allows it
/// (`heap_inline::box_f64`), else `neovm_jit_make_float`.
pub(crate) fn box_float(fb: &mut FunctionBuilder, rt: &RtCtx, v: ClifValue) -> ClifValue {
    super::heap_inline::box_f64(fb, rt, v)
}

pub(crate) fn guard_fixnum(
    fb: &mut FunctionBuilder,
    deopt: Block,
    v: ClifValue,
    known: &HashSet<ClifValue>,
) {
    // Redundant-guard elimination: a value provably a fixnum needs no runtime
    // guard. Within-block: a fixnum constant or range-checked+retagged arithmetic
    // result ([`is_known_fixnum`]). Cross-block: an operand the dataflow analysis
    // proved fixnum at this block's entry ([`compute_known_fixnum_slots`], seeded
    // into `known` by `lower_leaf_full`).
    if is_known_fixnum(fb, v) || known.contains(&v) {
        return;
    }
    let tag = band_imm_p(fb, v, FIXNUM_CHECK_MASK as i64);
    let is_fix = fb
        .ins()
        .icmp_imm_u(IntCC::Equal, tag, FIXNUM_CHECK_VALUE as i64);
    emit_guard(fb, deopt, is_fix);
}

/// Retag an untagged i64 `n` as a fixnum `Value`: `(n << 2) | 2`.
pub(crate) fn retag_fixnum(fb: &mut FunctionBuilder, n: ClifValue) -> ClifValue {
    RETAG_COUNT.with(|c| c.set(c.get() + 1));
    let shifted = ishl_imm_p(fb, n, FIXNUM_SHIFT as i64);
    bor_imm_p(fb, shifted, FIXNUM_CHECK_VALUE as i64)
}

/// Lower a fixnum-fast-path binary op (`Add`/`Sub`) with the exact parity the
/// interpreter uses (`vm.rs` `Op::Add`): require both operands be fixnums and
/// the result be in fixnum range, else deopt. Returns the tagged-fixnum result.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn lower_fixnum_binop(
    fb: &mut FunctionBuilder,
    deopt: Block,
    is_sub: bool,
    a: ClifValue,
    b: ClifValue,
    known: &HashSet<ClifValue>,
) -> ClifValue {
    guard_fixnum(fb, deopt, a, known);
    guard_fixnum(fb, deopt, b, known);

    // Untag (arithmetic shift right by 2 == GNU XFIXNUM), compute, range-check.
    let av = sshr_imm_p(fb, a, FIXNUM_SHIFT as i64);
    let bv = sshr_imm_p(fb, b, FIXNUM_SHIFT as i64);
    // Operands are <= 61-bit, so the i64 result cannot overflow; a fixnum-range
    // check is sufficient and matches the interpreter exactly.
    let res = if is_sub {
        fb.ins().isub(av, bv)
    } else {
        fb.ins().iadd(av, bv)
    };

    // Guard: MOST_NEGATIVE_FIXNUM <= res <= MOST_POSITIVE_FIXNUM.
    let ge_lo = icmp_imm_p(
        fb,
        IntCC::SignedGreaterThanOrEqual,
        res,
        Value::MOST_NEGATIVE_FIXNUM,
    );
    let le_hi = icmp_imm_p(
        fb,
        IntCC::SignedLessThanOrEqual,
        res,
        Value::MOST_POSITIVE_FIXNUM,
    );
    let in_range = fb.ins().band(ge_lo, le_hi);
    emit_guard(fb, deopt, in_range);

    retag_fixnum(fb, res)
}

/// A fixnum-fast-path unary opcode.
#[derive(Clone, Copy)]
pub(crate) enum UnaryKind {
    /// `1+`: n -> n + 1.
    Add1,
    /// `1-`: n -> n - 1.
    Sub1,
    /// unary `-`: n -> -n.
    Negate,
}

/// Lower a fixnum-fast-path unary op with exact interpreter parity (`vm.rs`
/// `Op::Add1`/`Op::Sub1`/`Op::Negate`): require a fixnum operand whose result
/// stays in range, else deopt. The single out-of-range input per op is the
/// boundary fixnum, so the interpreter's `n != BOUND` guard is reproduced
/// exactly rather than a post-compute range check.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn lower_fixnum_unop(
    fb: &mut FunctionBuilder,
    deopt: Block,
    kind: UnaryKind,
    a: ClifValue,
    known: &HashSet<ClifValue>,
) -> ClifValue {
    guard_fixnum(fb, deopt, a, known);
    let n = sshr_imm_p(fb, a, FIXNUM_SHIFT as i64);

    // The only input that leaves fixnum range is the op's boundary value.
    let bound = match kind {
        UnaryKind::Add1 => Value::MOST_POSITIVE_FIXNUM,
        UnaryKind::Sub1 | UnaryKind::Negate => Value::MOST_NEGATIVE_FIXNUM,
    };
    let in_range = icmp_imm_p(fb, IntCC::NotEqual, n, bound);
    emit_guard(fb, deopt, in_range);

    let res = match kind {
        UnaryKind::Add1 => iadd_imm_p(fb, n, 1),
        UnaryKind::Sub1 => iadd_imm_p(fb, n, -1),
        UnaryKind::Negate => fb.ins().ineg(n),
    };
    retag_fixnum(fb, res)
}

/// Lower a fixnum multiply with exact interpreter parity (`vm.rs` `Op::Mul`):
/// both operands fixnums and the exact product in fixnum range, else deopt.
///
/// Operands are <= 61-bit so the product is <= 122-bit; widening to `i128` makes
/// it exact, then a single range check covers both i64 overflow and
/// fixnum-range overflow at once.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn lower_fixnum_mul(
    fb: &mut FunctionBuilder,
    deopt: Block,
    a: ClifValue,
    b: ClifValue,
    known: &HashSet<ClifValue>,
) -> ClifValue {
    guard_fixnum(fb, deopt, a, known);
    guard_fixnum(fb, deopt, b, known);
    let av = sshr_imm_p(fb, a, FIXNUM_SHIFT as i64);
    let bv = sshr_imm_p(fb, b, FIXNUM_SHIFT as i64);

    let a128 = fb.ins().sextend(types::I128, av);
    let b128 = fb.ins().sextend(types::I128, bv);
    let prod = fb.ins().imul(a128, b128);

    let lo = fb.ins().iconst(types::I64, Value::MOST_NEGATIVE_FIXNUM);
    let hi = fb.ins().iconst(types::I64, Value::MOST_POSITIVE_FIXNUM);
    let lo128 = fb.ins().sextend(types::I128, lo);
    let hi128 = fb.ins().sextend(types::I128, hi);
    let ge = fb.ins().icmp(IntCC::SignedGreaterThanOrEqual, prod, lo128);
    let le = fb.ins().icmp(IntCC::SignedLessThanOrEqual, prod, hi128);
    let in_range = fb.ins().band(ge, le);
    emit_guard(fb, deopt, in_range);

    let res = fb.ins().ireduce(types::I64, prod);
    retag_fixnum(fb, res)
}

/// Lower fixnum `/` or `%` with exact interpreter parity (`vm.rs`
/// `Op::Div`/`Op::Rem`): both operands fixnums and the divisor nonzero, else
/// deopt (the interpreter's `/` builtin signals arith-error on zero). Rust and
/// CLIF `sdiv`/`srem` both truncate toward zero, matching the interpreter; the
/// operands are <= 61-bit so the i64 ops cannot trap.
///
/// STALE PARITY (dead code): the interpreter's `Op::Div` fast path now
/// range-checks and routes `MOST_NEGATIVE_FIXNUM / -1` to the `/` builtin
/// (bignum promotion, like GNU), so wiring this lowering up would require the
/// same range guard the unboxed MIR analogue `raw_fixnum_divrem` already has
/// (it deopts on the overflow rather than wrapping).
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn lower_fixnum_divrem(
    fb: &mut FunctionBuilder,
    deopt: Block,
    is_rem: bool,
    a: ClifValue,
    b: ClifValue,
    known: &HashSet<ClifValue>,
) -> ClifValue {
    guard_fixnum(fb, deopt, a, known);
    guard_fixnum(fb, deopt, b, known);
    let bv = sshr_imm_p(fb, b, FIXNUM_SHIFT as i64);
    let nonzero = icmp_imm_p(fb, IntCC::NotEqual, bv, 0);
    emit_guard(fb, deopt, nonzero);
    let av = sshr_imm_p(fb, a, FIXNUM_SHIFT as i64);
    let res = if is_rem {
        fb.ins().srem(av, bv)
    } else {
        fb.ins().sdiv(av, bv)
    };
    retag_fixnum(fb, res)
}

/// A non-allocating unary type/nil predicate. Inspects only the tagged bits;
/// never dereferences the value, allocates, or deopts.
#[derive(Clone, Copy)]
pub(crate) enum PredKind {
    /// `null`/`not`: value is nil.
    Null,
    /// `consp`: value is a cons.
    Consp,
    /// `stringp`: value is a string.
    Stringp,
    /// `listp`: value is nil or a cons.
    Listp,
}

/// Lower a type/nil predicate to `t`/`nil` via `select` (no branch, no deopt —
/// it matches the interpreter for any value by inspecting the tag bits).
pub(crate) fn lower_predicate(fb: &mut FunctionBuilder, kind: PredKind, a: ClifValue) -> ClifValue {
    let cond = match kind {
        PredKind::Null => fb
            .ins()
            .icmp_imm_u(IntCC::Equal, a, Value::NIL.bits() as i64),
        PredKind::Consp => {
            let tag = band_imm_p(fb, a, TAG_MASK as i64);
            icmp_imm_p(fb, IntCC::Equal, tag, TAG_CONS as i64)
        }
        PredKind::Stringp => {
            let tag = band_imm_p(fb, a, TAG_MASK as i64);
            icmp_imm_p(fb, IntCC::Equal, tag, TAG_STRING as i64)
        }
        PredKind::Listp => {
            let is_nil = fb
                .ins()
                .icmp_imm_u(IntCC::Equal, a, Value::NIL.bits() as i64);
            let tag = band_imm_p(fb, a, TAG_MASK as i64);
            let is_cons = icmp_imm_p(fb, IntCC::Equal, tag, TAG_CONS as i64);
            fb.ins().bor(is_nil, is_cons)
        }
    };
    let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
    let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
    fb.ins().select(cond, t, nil)
}

pub(crate) fn lower_predicate_flag(
    fb: &mut FunctionBuilder,
    kind: PredKind,
    a: ClifValue,
) -> ClifValue {
    match kind {
        PredKind::Null => fb
            .ins()
            .icmp_imm_u(IntCC::Equal, a, Value::NIL.bits() as i64),
        PredKind::Consp => {
            let tag = band_imm_p(fb, a, TAG_MASK as i64);
            icmp_imm_p(fb, IntCC::Equal, tag, TAG_CONS as i64)
        }
        PredKind::Stringp => {
            let tag = band_imm_p(fb, a, TAG_MASK as i64);
            icmp_imm_p(fb, IntCC::Equal, tag, TAG_STRING as i64)
        }
        PredKind::Listp => {
            let is_nil = fb
                .ins()
                .icmp_imm_u(IntCC::Equal, a, Value::NIL.bits() as i64);
            let tag = band_imm_p(fb, a, TAG_MASK as i64);
            let is_cons = icmp_imm_p(fb, IntCC::Equal, tag, TAG_CONS as i64);
            fb.ins().bor(is_nil, is_cons)
        }
    }
}

/// Lower `car`/`cdr` (and the `-safe` variants) with exact interpreter parity:
/// a cons yields the loaded field; otherwise plain car/cdr yields nil for nil
/// and deopts for anything else (the interpreter signals
/// `wrong-type-argument`), while car-safe/cdr-safe yield nil for ANY non-cons
/// (total, no deopt). Non-allocating; reading a cons field needs no SATB
/// barrier (the barrier is on writes), and there is no GC safepoint here.
///
/// One tag test splits the paths: a cons loads its field at once, and only a
/// non-cons tests for nil, deopting otherwise. Merging the cons and nil tests
/// before the guard cost a second tag branch on the cons path.
pub(crate) fn lower_car_cdr(
    fb: &mut FunctionBuilder,
    deopt: Option<Block>,
    is_cdr: bool,
    safe: bool,
    a: ClifValue,
) -> ClifValue {
    let tag = band_imm_p(fb, a, TAG_MASK as i64);
    let is_cons = icmp_imm_p(fb, IntCC::Equal, tag, TAG_CONS as i64);
    // The J0 harness (`jit_force_deopt`) fails every guard: send every input,
    // conses included, through the guarded branch.
    let to_cons = if !safe && jit_force_deopt() {
        fb.ins().iconst(types::I8, 0)
    } else {
        is_cons
    };

    // Branch: cons -> load the field; nil -> nil. The result flows through a
    // fresh SSA variable (Cranelift inserts the phi at the merge).
    let res = fb.declare_var(types::I64);
    let cons_blk = fb.create_block();
    let nil_blk = fb.create_block();
    let merge = fb.create_block();
    fb.ins().brif(to_cons, cons_blk, &[], nil_blk, &[]);

    fb.switch_to_block(cons_blk);
    let ptr = band_imm_p(fb, a, !(TAG_MASK as i64));
    let offset = if is_cdr {
        ConsCell::CDR_OFFSET
    } else {
        ConsCell::CAR_OFFSET
    };
    let field = fb
        .ins()
        .load(types::I64, MemFlagsData::trusted(), ptr, offset as i32);
    fb.def_var(res, field);
    fb.ins().jump(merge, &[]);

    fb.switch_to_block(nil_blk);
    if safe {
        // -safe variants: ANY non-cons yields nil.
        let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
        fb.def_var(res, nil);
    } else {
        let is_nil = fb
            .ins()
            .icmp_imm_u(IntCC::Equal, a, Value::NIL.bits() as i64);
        emit_guard(
            fb,
            deopt.expect("guarded car/cdr lowers with a deopt site"),
            is_nil,
        );
        fb.def_var(res, a); // nil -> nil (a holds nil past the guard)
    }
    fb.ins().jump(merge, &[]);

    fb.switch_to_block(merge);
    fb.use_var(res)
}

/// A plain vector or record slot, located inline: what `aref` reads and
/// `aset` stores.
pub(crate) struct PlainSlot {
    /// The untagged object (its `VecLikeHeader`/`GcHeader` address).
    pub(crate) object: ClifValue,
    /// The slot's address.
    pub(crate) slot: ClifValue,
}

/// The checks `aref` and `aset` share, emitted inline — the fast path of
/// `neovm_jit_aref`/`_aset`: a vector or record and a fixnum index in range,
/// as GNU `Baref`/`Baset` (no slot-0 test: P3.2 L0.9; the measurement knob
/// `NEOVM_JIT_AREF_SLOT0` re-emits the retired one). With `owned_probe` (the
/// `LispValueVec::jit_owned_probe` answer) it also refuses mapped storage,
/// which a store must copy first. Branches to `slow` when any check fails
/// and leaves the builder in a fresh sealed block with every check passed.
///
/// Returns `None`, emitting nothing, when this build's vector storage does
/// not keep its element pointer and length at offsets every storage kind
/// shares (`LispValueVec::jit_slice_offsets`). The two ops share this one
/// emitter so their shape tests cannot drift apart.
pub(crate) fn emit_plain_slot_address(
    fb: &mut FunctionBuilder,
    array: ClifValue,
    index: ClifValue,
    slow: Block,
    owned_probe: Option<(usize, usize)>,
) -> Option<PlainSlot> {
    use neovm_value::tagged::header::{VecLikeHeader, VecLikeType, VectorObj};
    let (ptr_off, len_off) = super::jit_layout::heap::value_vec_slice_offsets()?;
    const_assert_vector_record_share_layout();
    let data_off = core::mem::offset_of!(VectorObj, data);
    let type_off = core::mem::offset_of!(VecLikeHeader, type_tag);

    let tag = band_imm_p(fb, array, TAG_MASK as i64);
    let is_veclike = icmp_imm_p(
        fb,
        IntCC::Equal,
        tag,
        neovm_value::tagged::value::TAG_VECLIKE as i64,
    );
    let index_tag = band_imm_p(fb, index, FIXNUM_CHECK_MASK as i64);
    let is_fixnum = icmp_imm_p(fb, IntCC::Equal, index_tag, FIXNUM_CHECK_VALUE as i64);
    let shapes = fb.ins().band(is_veclike, is_fixnum);
    let typed = fb.create_block();
    fb.ins().brif(shapes, typed, &[], slow, &[]);
    fb.switch_to_block(typed);
    fb.seal_block(typed);
    let object = band_imm_p(fb, array, !(TAG_MASK as i64));
    let type_tag = fb
        .ins()
        .load(types::I8, MemFlagsData::trusted(), object, type_off as i32);
    let is_vector = fb
        .ins()
        .icmp_imm_u(IntCC::Equal, type_tag, VecLikeType::Vector as u8 as i64);
    let is_record = fb
        .ins()
        .icmp_imm_u(IntCC::Equal, type_tag, VecLikeType::Record as u8 as i64);
    let either = fb.ins().bor(is_vector, is_record);
    let ranged = fb.create_block();
    fb.ins().brif(either, ranged, &[], slow, &[]);
    fb.switch_to_block(ranged);
    fb.seal_block(ranged);
    if let Some((disc_off, mapped_word)) = owned_probe {
        // Mapped (image) storage: the store must copy it first (the shim's
        // `ensure_owned`).
        let disc = fb.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            object,
            (data_off + disc_off) as i32,
        );
        let mapped = fb.ins().icmp_imm_u(IntCC::Equal, disc, mapped_word as i64);
        let owned = fb.create_block();
        fb.ins().brif(mapped, slow, &[], owned, &[]);
        fb.switch_to_block(owned);
        fb.seal_block(owned);
    }
    let len = fb.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        object,
        (data_off + len_off) as i32,
    );
    let slots = fb.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        object,
        (data_off + ptr_off) as i32,
    );
    let i = sshr_imm_p(fb, index, FIXNUM_SHIFT as i64);
    // Unsigned: a negative index is out of range too.
    let in_range = fb.ins().icmp(IntCC::UnsignedLessThan, i, len);
    let plain = fb.create_block();
    fb.ins().brif(in_range, plain, &[], slow, &[]);
    fb.switch_to_block(plain);
    fb.seal_block(plain);
    if !jit_aref_slot0_on() {
        // No in-band tagged vectors exist (P3.2 L0.8): a vector or record
        // slot is the slot, as in GNU `Baref`.
        let byte_off = ishl_imm_p(fb, i, 3);
        let slot = fb.ins().iadd(slots, byte_off);
        return Some(PlainSlot { object, slot });
    }
    // `NEOVM_JIT_AREF_SLOT0` (measurement only): the retired slot-0 test. A
    // vector of two or more slots whose slot 0 is the old bool-vector tag, or
    // of `char_table_min_len` or more whose slot 0 is the old char-table tag
    // (vectors only), goes to the shim. `i < len` put slot 0 in bounds.
    let (char_table_tag, bool_vector_tag, char_table_min_len) =
        neovm_text::emacs_core::chartable::inline_vector_tag_shape();
    let first = fb.ins().load(types::I64, MemFlagsData::trusted(), slots, 0);
    let is_bool_vector = icmp_imm_p(fb, IntCC::Equal, first, bool_vector_tag as i64);
    let is_char_table_tag = icmp_imm_p(fb, IntCC::Equal, first, char_table_tag as i64);
    let long_enough = icmp_imm_p(
        fb,
        IntCC::UnsignedGreaterThanOrEqual,
        len,
        char_table_min_len as i64,
    );
    let char_table = fb.ins().band(is_char_table_tag, long_enough);
    let char_table = fb.ins().band(char_table, is_vector);
    let tagged = fb.ins().bor(is_bool_vector, char_table);
    let two_or_more = icmp_imm_p(fb, IntCC::UnsignedGreaterThanOrEqual, len, 2);
    let not_plain = fb.ins().band(tagged, two_or_more);
    let located = fb.create_block();
    fb.ins().brif(not_plain, slow, &[], located, &[]);
    fb.switch_to_block(located);
    fb.seal_block(located);
    let byte_off = ishl_imm_p(fb, i, 3);
    let slot = fb.ins().iadd(slots, byte_off);
    Some(PlainSlot { object, slot })
}

/// `aref` of a plain vector or record, read inline — GNU `Baref`'s
/// in-bytecode path. Emits the checks `neovm_jit_aref`'s fast path makes
/// ([`emit_plain_slot_address`]), branching to `slow` when any fails; on
/// success defines `res` as the slot and jumps to `merge`. The shim was ~60
/// instructions per `aref` with the call: 63M arefs in elb nbody.
///
/// Returns `false`, emitting nothing, when the layout probes fail.
fn emit_inline_aref(
    fb: &mut FunctionBuilder,
    array: ClifValue,
    index: ClifValue,
    slow: Block,
    res: Variable,
    merge: Block,
) -> bool {
    let Some(PlainSlot { slot, .. }) = emit_plain_slot_address(fb, array, index, slow, None) else {
        return false;
    };
    let element = fb.ins().load(types::I64, MemFlagsData::trusted(), slot, 0);
    fb.def_var(res, element);
    fb.ins().jump(merge, &[]);
    true
}

/// I1 (design `p1-2-builtin-intrinsics` §2.7): `aref` of a string whose
/// characters are one byte each -- unibyte, or multibyte with as many bytes
/// as characters (all ASCII) -- at an in-range fixnum index, read inline:
/// exactly `aref_fast`'s string arm (the rule is documented with the layout
/// constants on `LispString`). Branches to `slow` when any test fails;
/// on success defines `res` as the tagged character and jumps to `merge`.
/// JIT only (baked layout offsets). About a dozen instructions where the
/// shim call cost ~65 (dhrystone indexes strings 90M times).
fn emit_inline_string_aref(
    fb: &mut FunctionBuilder,
    array: ClifValue,
    index: ClifValue,
    slow: Block,
    res: Variable,
    merge: Block,
) -> bool {
    use neovm_value::heap_types::LispString;
    use neovm_value::tagged::header::StringObj;
    let base = core::mem::offset_of!(StringObj, data);
    let flags = MemFlagsData::trusted();
    let tag = band_imm_p(fb, array, TAG_MASK as i64);
    let is_string = icmp_imm_p(fb, IntCC::Equal, tag, TAG_STRING as i64);
    let index_tag = band_imm_p(fb, index, FIXNUM_CHECK_MASK as i64);
    let is_fixnum = icmp_imm_p(fb, IntCC::Equal, index_tag, FIXNUM_CHECK_VALUE as i64);
    let shapes = fb.ins().band(is_string, is_fixnum);
    let typed = fb.create_block();
    fb.ins().brif(shapes, typed, &[], slow, &[]);
    fb.switch_to_block(typed);
    fb.seal_block(typed);
    let object = band_imm_p(fb, array, !(TAG_MASK as i64));
    let size = fb.ins().load(
        types::I64,
        flags,
        object,
        (base + LispString::JIT_SIZE_OFFSET) as i32,
    );
    let size_byte = fb.ins().load(
        types::I64,
        flags,
        object,
        (base + LispString::JIT_SIZE_BYTE_OFFSET) as i32,
    );
    let i = sshr_imm_p(fb, index, FIXNUM_SHIFT as i64);
    // Unsigned: a negative index is out of range too.
    let in_range = fb.ins().icmp(IntCC::UnsignedLessThan, i, size);
    let unibyte = icmp_imm_p(fb, IntCC::SignedLessThan, size_byte, 0);
    let all_ascii = fb.ins().icmp(IntCC::Equal, size_byte, size);
    let one_byte_chars = fb.ins().bor(unibyte, all_ascii);
    let ok = fb.ins().band(in_range, one_byte_chars);
    let load = fb.create_block();
    fb.ins().brif(ok, load, &[], slow, &[]);
    fb.switch_to_block(load);
    fb.seal_block(load);
    let data = fb.ins().load(
        types::I64,
        flags,
        object,
        (base + LispString::JIT_DATA_OFFSET) as i32,
    );
    let at = fb.ins().iadd(data, i);
    let byte = fb.ins().uload8(types::I64, flags, at, 0);
    let shifted = ishl_imm_p(fb, byte, FIXNUM_SHIFT as i64);
    let character = bor_imm_p(fb, shifted, FIXNUM_CHECK_VALUE as i64);
    fb.def_var(res, character);
    fb.ins().jump(merge, &[]);
    super::leaf_abi::note_string_inline_site(super::leaf_abi::StringInline::Aref);
    #[cfg(debug_assertions)]
    STRING_AREF_INLINE_EMITTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

/// Compiler-only operands after the String and fixnum shape guards.
/// `basic_ok` is the I8 zero/one conjunction of range and owned-storage checks.
struct StringAsetAdmissionValues {
    object: ClifValue,
    size: ClifValue,
    size_byte: ClifValue,
    code: ClifValue,
    basic_ok: ClifValue,
}

/// Observed GEN0 admission keeps the normal unibyte path separate from the
/// ASCII-multibyte predicates. Every nonzero atomic owner mark refuses before
/// the store; no callback or safepoint separates that test from the byte write.
/// Returns the unsealed common store block, whose caller emits one data load,
/// byte store and result. Off, Eager and GEN1 retain their existing admission.
fn emit_observed_string_aset_admission(
    fb: &mut FunctionBuilder,
    values: StringAsetAdmissionValues,
    slow: Block,
) -> Block {
    use super::jit_layout::heap::GC_HEADER_COLLECTION_OBSERVED_OFFSET;
    use neovm_value::heap_types::LispString;
    let StringAsetAdmissionValues {
        object,
        size,
        size_byte,
        code,
        basic_ok,
    } = values;
    let flags = MemFlagsData::trusted();
    let mark_address = iadd_imm_p(fb, object, GC_HEADER_COLLECTION_OBSERVED_OFFSET as i64);
    let marked = fb.ins().atomic_load(types::I8, flags, mark_address);
    // I8 comparisons/Boolean operations produce zero or one. Unsigned
    // comparison therefore admits exactly basic_ok == 1 and marked == 0.
    let admitted = fb.ins().icmp(IntCC::UnsignedGreaterThan, basic_ok, marked);
    let classify = fb.create_block();
    let unibyte = fb.create_block();
    let multibyte = fb.create_block();
    fb.set_cold_block(multibyte);
    let store = fb.create_block();
    fb.ins().brif(admitted, classify, &[], slow, &[]);
    fb.switch_to_block(classify);
    fb.seal_block(classify);
    let normally_unibyte = icmp_imm_p(
        fb,
        IntCC::Equal,
        size_byte,
        LispString::JIT_SIZE_BYTE_UNIBYTE,
    );
    fb.ins()
        .brif(normally_unibyte, unibyte, &[], multibyte, &[]);
    fb.switch_to_block(unibyte);
    fb.seal_block(unibyte);
    let byte_fits = icmp_imm_p(fb, IntCC::UnsignedLessThanOrEqual, code, 0xff);
    fb.ins().brif(byte_fits, store, &[], slow, &[]);
    fb.switch_to_block(multibyte);
    fb.seal_block(multibyte);
    let all_ascii = fb.ins().icmp(IntCC::Equal, size_byte, size);
    let ascii_fits = icmp_imm_p(fb, IntCC::UnsignedLessThanOrEqual, code, 0x7f);
    let fits = fb.ins().band(all_ascii, ascii_fits);
    fb.ins().brif(fits, store, &[], slow, &[]);
    store
}

/// I2: `aset` of a character into a string without changing its width,
/// inline -- exactly `aset_fast`'s string arm where it stores in place:
/// owned storage (a borrowed or read-only string is copied by the shim
/// first), an in-range fixnum index, and a fixnum VALUE that is a byte
/// (0..=255) for a normally allocated unibyte string or ASCII (0..=127) for
/// an all-ASCII multibyte one. A non-string leaves after the tag test
/// alone. Like GNU `Baset`, it never consults `aset`'s function cell.
/// No write barrier: string bytes hold no references. Branches to `slow`
/// on any miss; on success defines `res` as VALUE and jumps to `merge`.
fn emit_inline_string_aset(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    operands: [ClifValue; 3],
    slow: Block,
    res: Variable,
    merge: Block,
) -> bool {
    use neovm_value::heap_types::LispString;
    use neovm_value::tagged::header::StringObj;
    let [array, index, value] = operands;
    let base = core::mem::offset_of!(StringObj, data);
    let flags = MemFlagsData::trusted();
    // The string test first and alone: every `aset` site runs this prefix,
    // and a vector or record store (the common case, which the shim serves)
    // must leave after one tag test, not after the whole predicate below
    // (nbody paid +4% instructions for it).
    let tag = band_imm_p(fb, array, TAG_MASK as i64);
    let is_string = icmp_imm_p(fb, IntCC::Equal, tag, TAG_STRING as i64);
    let string_block = fb.create_block();
    fb.ins().brif(is_string, string_block, &[], slow, &[]);
    fb.switch_to_block(string_block);
    fb.seal_block(string_block);
    let index_tag = band_imm_p(fb, index, FIXNUM_CHECK_MASK as i64);
    let index_fixnum = icmp_imm_p(fb, IntCC::Equal, index_tag, FIXNUM_CHECK_VALUE as i64);
    let value_tag = band_imm_p(fb, value, FIXNUM_CHECK_MASK as i64);
    let value_fixnum = icmp_imm_p(fb, IntCC::Equal, value_tag, FIXNUM_CHECK_VALUE as i64);
    let shapes = fb.ins().band(index_fixnum, value_fixnum);
    let typed = fb.create_block();
    fb.ins().brif(shapes, typed, &[], slow, &[]);
    fb.switch_to_block(typed);
    fb.seal_block(typed);
    let object = band_imm_p(fb, array, !(TAG_MASK as i64));
    let size = fb.ins().load(
        types::I64,
        flags,
        object,
        (base + LispString::JIT_SIZE_OFFSET) as i32,
    );
    let size_byte = fb.ins().load(
        types::I64,
        flags,
        object,
        (base + LispString::JIT_SIZE_BYTE_OFFSET) as i32,
    );
    // String bytes need no GC barrier, so GEN0 and GEN1 share one observed
    // gate: a marked owner refuses to the setter, which journals it.
    let observed =
        super::jit_gen0_collection_journal_on() && !super::jit_gen0_collection_journal_eager();
    // Capacity is ordinary exclusive payload state, exactly as in OFF.
    let capacity = fb.ins().load(
        types::I64,
        flags,
        object,
        (base + LispString::JIT_STORAGE_CAPACITY_OFFSET) as i32,
    );
    let i = sshr_imm_p(fb, index, FIXNUM_SHIFT as i64);
    let code = sshr_imm_p(fb, value, FIXNUM_SHIFT as i64);
    // Unsigned: a negative index or code is out of range too.
    let in_range = fb.ins().icmp(IntCC::UnsignedLessThan, i, size);
    let owned = icmp_imm_p(fb, IntCC::NotEqual, capacity, 0);
    let store = if observed {
        let basic_ok = fb.ins().band(in_range, owned);
        emit_observed_string_aset_admission(
            fb,
            StringAsetAdmissionValues {
                object,
                size,
                size_byte,
                code,
                basic_ok,
            },
            slow,
        )
    } else {
        let unibyte = icmp_imm_p(
            fb,
            IntCC::Equal,
            size_byte,
            LispString::JIT_SIZE_BYTE_UNIBYTE,
        );
        let byte = icmp_imm_p(fb, IntCC::UnsignedLessThanOrEqual, code, 0xff);
        let unibyte_fits = fb.ins().band(unibyte, byte);
        let all_ascii = fb.ins().icmp(IntCC::Equal, size_byte, size);
        let ascii = icmp_imm_p(fb, IntCC::UnsignedLessThanOrEqual, code, 0x7f);
        let ascii_fits = fb.ins().band(all_ascii, ascii);
        let fits = fb.ins().bor(unibyte_fits, ascii_fits);
        let ok = fb.ins().band(in_range, owned);
        let ok = fb.ins().band(ok, fits);
        let store = fb.create_block();
        fb.ins().brif(ok, store, &[], slow, &[]);
        store
    };
    fb.switch_to_block(store);
    fb.seal_block(store);
    let data = fb.ins().load(
        rt.ptr_ty,
        flags,
        object,
        (base + LispString::JIT_DATA_OFFSET) as i32,
    );
    let at = fb.ins().iadd(data, i);
    if super::jit_gen0_collection_journal_eager() {
        let record = rt
            .refs
            .try_get(fb.func, Shim::StringCollectionWrite)
            .expect("string-collection-journal refs");
        fb.ins().call(record, &[array]);
    }
    fb.ins().istore8(flags, code, at, 0);
    fb.def_var(res, value);
    fb.ins().jump(merge, &[]);
    super::leaf_abi::note_string_inline_site(super::leaf_abi::StringInline::Aset);
    #[cfg(debug_assertions)]
    STRING_ASET_INLINE_EMITTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

/// How many I1/I2 sites were emitted (debug builds): a correctness test
/// alone cannot tell the inline path from the shim.
#[cfg(debug_assertions)]
pub(crate) static STRING_AREF_INLINE_EMITTED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(debug_assertions)]
pub(crate) static STRING_ASET_INLINE_EMITTED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// `type-of` / `cl-type-of` of a record, answered inline at an armed spec
/// site: `record_type_of`, which is slot 0, or slot 1 of slot 0 when slot 0
/// is itself a record of two or more slots (an EIEIO object's class). The
/// arming test is `subr_spec_armed`'s fast answer — the site's epoch is the
/// obarray's, no compiler overrides — plus `debug-on-next-call` down (its
/// memoized cell resolved and false) and `maybe_quit_hot_ok` (no quit, signal,
/// profiler tick or bound `throw-on-input`: those take the shim, which polls
/// first, as GNU's `Bcall` does). Anything else, a non-record or a record of
/// no slots included, continues in the block this leaves current, where the
/// caller emits the shim call. Every length is read only after its object's
/// type tag says record. Returns the merge block and the result variable the
/// hit path defined; the caller defines it on its own path and jumps to the
/// merge. `None`, emitting nothing, when a layout probe fails.
///
/// Every `cl-defstruct` accessor and predicate asks `(type-of x)`; through
/// `neovm_jit_pred_spec` that was ~100 instructions a call, 2,508 per
/// elb-eieio repeat.
/// Lower a Tier-A buffer read INLINE -- the load itself, in place of a call to
/// `neovm_jit_cbsym_read` that performs it on the caller's behalf.
///
/// GNU answers each of these with a single bytecode opcode reading a field of
/// `current_buffer` (`Bpoint`, `Bpoint_min`); the shim's own prologue and
/// epilogue cost more than the load, which is why `(point-min)` measured 78
/// instructions against GNU's 2.
///
/// Returns a STATUS value with the shim's own meaning -- `STATUS_OK` with the
/// answer already in `call_result_slot`, or `STATUS_NEED_GENERIC` -- so the
/// call site's existing merge handles both paths unchanged. Returns `None` to
/// emit nothing at all and keep the shim: for any `which` not handled here,
/// and for any layout probe that could not prove what it found.
///
/// Everything that is not a plain field read bounces to the generic path: no
/// current buffer or the symbol no longer being a plain builtin. Selection
/// writers validate the direct Buffer designator and clear it before removal.
///
/// SOUNDNESS: the loads are `MemFlagsData::trusted()`, which is `notrap` and
/// `aligned` and deliberately NOT `readonly`. `dispatch.rs`'s ANTI-REQUIREMENT
/// says buffer state must never be value-numbered across a `CallBuiltinSym`
/// op, and that still holds with the read inlined -- not because the call is
/// opaque any more, but because cranelift gives `Opcode::Call` memory-fence
/// semantics (`inst_predicates.rs`), so a load after a call cannot forward
/// from one before it, and only a `readonly` load is pure enough for the
/// egraph to hoist. Marking these `readonly` would break exactly that.
/// How many Tier-A sites were lowered inline, so a test can tell "the inline
/// path answered" from "the emitter declined and the shim answered" -- which
/// a correctness assertion alone cannot distinguish.
#[cfg(debug_assertions)]
pub(crate) static INLINE_CBSYM_READ_EMITTED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Copied read observer for the re-homed eval test (C4/N2: the static stays
/// private and only the value copies out).
#[cfg(all(debug_assertions, any(test, feature = "test-support")))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn inline_cbsym_read_emitted_for_test() -> usize {
    INLINE_CBSYM_READ_EMITTED.load(std::sync::atomic::Ordering::Relaxed)
}

fn emit_inline_cbsym_read(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    which: u8,
    sym: u32,
) -> Option<ClifValue> {
    use super::jit_layout::CONTEXT_BUFFERS_OFFSET;
    use super::jit_layout::buffer_walk as jit_layout;
    use neovm_edit::buffer::buffer::Buffer;

    // Two shapes. The position reads answer a 1-based Lisp CHARACTER position;
    // `bobp`/`eobp` compare point against an accessible bound in the BYTE
    // coordinate and answer t/nil -- GNU's `Fbobp' is `PT == BEGV'. Reading
    // the character coordinate for those would compare the wrong pair of
    // coordinates and still typecheck, which is why both sets of offsets
    // exist.
    let (field_off, bound_off) = match which {
        CBSYM_A_POINT => (Buffer::POINT_CHAR_POS_OFFSET, None),
        CBSYM_A_POINT_MIN => (Buffer::BEGV_CHAR_POS_OFFSET, None),
        CBSYM_A_POINT_MAX => (Buffer::ZV_CHAR_POS_OFFSET, None),
        CBSYM_A_BOBP => (
            Buffer::POINT_EMACS_BYTE_POS_OFFSET,
            Some(Buffer::BEGV_EMACS_BYTE_POS_OFFSET),
        ),
        CBSYM_A_EOBP => (
            Buffer::POINT_EMACS_BYTE_POS_OFFSET,
            Some(Buffer::ZV_EMACS_BYTE_POS_OFFSET),
        ),
        _ => return None,
    };
    let Some((bits_addr, bits_mask)) =
        // SAFETY: round-trip of interned ids stored in JIT lowering descriptors (peer seal N8).
        crate::emacs_core::eval::builtin_sym_bit_probe(unsafe { neovm_value::intern::SymId::from_raw(sym) })
    else {
        return None;
    };
    let flags = MemFlagsData::trusted();
    let current = CONTEXT_BUFFERS_OFFSET + jit_layout::BUFFER_MANAGER_CURRENT_PTR_OFFSET;

    let miss = fb.create_block();
    let done = fb.create_block();
    let status = fb.declare_var(types::I64);

    // Arming, and the ONLY dynamic test the shim makes: is the symbol still a
    // plain builtin? (Its arity check and the harness override are both
    // compile-time here.) A bitmap word and a mask, both baked.
    let bits_ptr = fb.ins().iconst(rt.ptr_ty, bits_addr as i64);
    let word = fb.ins().load(types::I64, flags, bits_ptr, 0);
    let armed = band_imm_p(fb, word, bits_mask as i64);
    let has_buffer = fb.create_block();
    fb.ins().brif(armed, has_buffer, &[], miss, &[]);

    // Is there a current buffer at all?
    fb.switch_to_block(has_buffer);
    fb.seal_block(has_buffer);
    let vmctx = fb.use_var(rt.vmctx_var);
    // This private pointer changes on buffer switches. Unlike immutable World
    // allocation bases, it must be reloaded after every callback.
    let buffer = fb.ins().load(rt.ptr_ty, flags, vmctx, current as i32);
    let read = fb.create_block();
    let occupied = icmp_imm_p(fb, IntCC::NotEqual, buffer, 0);
    fb.ins().brif(occupied, read, &[], miss, &[]);

    // The read itself.
    fb.switch_to_block(read);
    fb.seal_block(read);
    let field = fb.ins().load(types::I64, flags, buffer, field_off as i32);
    let tagged = match bound_off {
        // A position: GNU's 1-based Lisp coordinate, tagged.
        None => {
            let lisp = fb.ins().iadd_imm_s(field, 1);
            retag_fixnum(fb, lisp)
        }
        // A bound test: `PT == BEGV` / `PT == ZV`, answered as t or nil.
        Some(bound_off) => {
            let bound = fb.ins().load(types::I64, flags, buffer, bound_off as i32);
            let at_bound = fb.ins().icmp(IntCC::Equal, field, bound);
            let yes = fb.ins().iconst(types::I64, Value::T.bits() as i64);
            let no = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
            fb.ins().select(at_bound, yes, no)
        }
    };
    fb.ins()
        .stack_store(rt.ptr_ty, tagged, rt.call_result_slot, 0);
    let ok = fb.ins().iconst(types::I64, STATUS_OK);
    fb.def_var(status, ok);
    fb.ins().jump(done, &[]);

    fb.switch_to_block(miss);
    fb.seal_block(miss);
    let need_generic = fb.ins().iconst(types::I64, STATUS_NEED_GENERIC);
    fb.def_var(status, need_generic);
    fb.ins().jump(done, &[]);

    fb.switch_to_block(done);
    fb.seal_block(done);
    #[cfg(debug_assertions)]
    INLINE_CBSYM_READ_EMITTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(fb.use_var(status))
}

fn emit_inline_record_type_of(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    slot: ClifValue,
    arg: ClifValue,
) -> Option<(Block, Variable)> {
    use super::jit_layout::CONTEXT_ATTENTION_OFFSET;
    use super::jit_layout::{DISPATCH_DEBUG_FWD_OFFSET, DISPATCH_FUNCTION_EPOCH_OFFSET};
    use neovm_value::forward::LISP_BOOL_FWD_VALUE_OFFSET;
    use neovm_value::tagged::header::{VecLikeHeader, VecLikeType, VectorObj};
    let (ptr_off, len_off) = super::jit_layout::heap::value_vec_slice_offsets()?;
    const_assert_vector_record_share_layout();
    let data_off = core::mem::offset_of!(VectorObj, data);
    let type_off = core::mem::offset_of!(VecLikeHeader, type_tag);
    let slot_epoch_off = super::spec_slot::SPEC_SLOT_EPOCH_OFFSET;
    let flags = MemFlagsData::trusted();
    debug_assert_eq!(Value::NIL.bits(), 0, "the clear test ORs nil words");
    let record_tag = VecLikeType::Record as u8 as i64;

    let miss = fb.create_block();
    let merge = fb.create_block();
    let res = fb.declare_var(types::I64);
    // Stage 1: a veclike argument, the one test a miss usually fails.
    let tag = band_imm_p(fb, arg, TAG_MASK as i64);
    let veclike = icmp_imm_p(
        fb,
        IntCC::Equal,
        tag,
        neovm_value::tagged::value::TAG_VECLIKE as i64,
    );
    let stage2 = fb.create_block();
    fb.ins().brif(veclike, stage2, &[], miss, &[]);
    // Stage 2: arming, the quit poll's fast test, and a record. Every flag
    // and word that must be clear is ORed into one test (nil is zero).
    fb.switch_to_block(stage2);
    fb.seal_block(stage2);
    let vmctx = fb.use_var(rt.vmctx_var);
    let dispatch = super::jit_layout::emit_dispatch_cells_base(fb, vmctx);
    let epoch = fb.ins().load(
        types::I64,
        flags,
        dispatch,
        DISPATCH_FUNCTION_EPOCH_OFFSET as i32,
    );
    let armed_epoch = fb
        .ins()
        .load(types::I64, flags, slot, slot_epoch_off as i32);
    let epoch_ok = fb.ins().icmp(IntCC::Equal, epoch, armed_epoch);
    // `quit-flag`, a bound `throw-on-input` and active compiler overrides:
    // the Context's attention word under the inline entry mask.
    let attention = fb
        .ins()
        .uload32(flags, vmctx, CONTEXT_ATTENTION_OFFSET as i32);
    let attention = band_imm_p(
        fb,
        attention,
        i64::from(crate::emacs_core::eval::AttentionMask::INLINE_ENTRY.bits()),
    );
    // The profiler tick, a pending OS signal and every raised cross-thread
    // quit request: one word. A JIT-only bake of a process address (this
    // emitter is gated `!aot` at its call site).
    let async_addr = fb.ins().iconst(
        rt.ptr_ty,
        crate::emacs_core::eval::ASYNC_ATTENTION.addr() as i64,
    );
    let async_word = fb.ins().uload32(flags, async_addr, 0);
    // The `debug-on-next-call` cell: never null (an unresolved cell names a
    // stand-in that reads armed).
    let cell = fb
        .ins()
        .load(rt.ptr_ty, flags, dispatch, DISPATCH_DEBUG_FWD_OFFSET as i32);
    let debug = super::atomic_forward::load_bool(fb, cell, LISP_BOOL_FWD_VALUE_OFFSET);
    let object = band_imm_p(fb, arg, !(TAG_MASK as i64));
    let type_tag = fb.ins().uload8(types::I64, flags, object, type_off as i32);
    let not_record = fb.ins().bxor_imm_u(type_tag, record_tag);
    let set = fb.ins().bor(attention, async_word);
    let set = fb.ins().bor(set, debug);
    let set = fb.ins().bor(set, not_record);
    let clear = icmp_imm_p(fb, IntCC::Equal, set, 0);
    let stage2_ok = fb.ins().band(epoch_ok, clear);
    let sized = fb.create_block();
    fb.ins().brif(stage2_ok, sized, &[], miss, &[]);
    // Stage 3: a record of one or more slots.
    fb.switch_to_block(sized);
    fb.seal_block(sized);
    let len = fb
        .ins()
        .load(types::I64, flags, object, (data_off + len_off) as i32);
    let has_slot = icmp_imm_p(fb, IntCC::NotEqual, len, 0);
    let hit = fb.create_block();
    fb.ins().brif(has_slot, hit, &[], miss, &[]);
    fb.switch_to_block(miss);
    // All three edges into `miss` exist now.
    fb.seal_block(miss);
    // The hit: slot 0, which is the answer unless it is a class record.
    fb.switch_to_block(hit);
    fb.seal_block(hit);
    let slots = fb
        .ins()
        .load(types::I64, flags, object, (data_off + ptr_off) as i32);
    let tag_slot = fb.ins().load(types::I64, flags, slots, 0);
    fb.def_var(res, tag_slot);
    let tag_slot_tag = band_imm_p(fb, tag_slot, TAG_MASK as i64);
    let tag_slot_veclike = icmp_imm_p(
        fb,
        IntCC::Equal,
        tag_slot_tag,
        neovm_value::tagged::value::TAG_VECLIKE as i64,
    );
    let class = fb.create_block();
    fb.ins().brif(tag_slot_veclike, class, &[], merge, &[]);
    fb.switch_to_block(class);
    fb.seal_block(class);
    let class_object = band_imm_p(fb, tag_slot, !(TAG_MASK as i64));
    let class_type = fb
        .ins()
        .uload8(types::I64, flags, class_object, type_off as i32);
    let class_is_record = icmp_imm_p(fb, IntCC::Equal, class_type, record_tag);
    let class_sized = fb.create_block();
    fb.ins().brif(class_is_record, class_sized, &[], merge, &[]);
    fb.switch_to_block(class_sized);
    fb.seal_block(class_sized);
    let class_len = fb
        .ins()
        .load(types::I64, flags, class_object, (data_off + len_off) as i32);
    let two_or_more = icmp_imm_p(fb, IntCC::UnsignedGreaterThan, class_len, 1);
    let name = fb.create_block();
    fb.ins().brif(two_or_more, name, &[], merge, &[]);
    fb.switch_to_block(name);
    fb.seal_block(name);
    let class_slots = fb
        .ins()
        .load(types::I64, flags, class_object, (data_off + ptr_off) as i32);
    let class_name = fb.ins().load(types::I64, flags, class_slots, 8);
    fb.def_var(res, class_name);
    fb.ins().jump(merge, &[]);
    fb.switch_to_block(miss);
    Some((merge, res))
}

/// The entry guards shared by the inline predicate lowerings: exactly the
/// gate [`neovm_jit_pred_spec`] makes before its fast path
/// (`ctx.debug_on_next_call_is_armed () || ctx.depth >= ctx.max_depth ||
/// !subr_spec_armed`), folded into one test so a miss costs one branch.
///
/// * the site's armed epoch against the obarray's `function_epoch`
///   (`subr_spec_armed`'s fast test; a redefinition moves the epoch);
/// * the Context attention word under [`AttentionMask::INLINE_ENTRY`] (the
///   quit flag, `throw-on-input`, active compiler overrides — the poll the
///   skipped call would make, and the overrides that shadow function cells
///   invisibly to the epoch);
/// * the async attention word (profiler tick, pending OS signal, raised
///   quit requests);
/// * `debug-on-next-call`;
/// * the eval-depth limit. The shipped inline `type-of` template omits this
///   one (its callee would count against `max-lisp-eval-depth`); a predicate
///   site must not, or a call at the limit would answer instead of raising
///   GNU's `excessive-lisp-nesting`. Two loads and a compare buy the shim's
///   exact behaviour.
///
/// Emits the branch to a fresh `miss` block and leaves the builder in the
/// armed continuation. The caller seals `miss` once its last incoming edge
/// exists (the shim-call edge, plus any predicate-specific bounce), and fills
/// it with the unchanged `neovm_jit_pred_spec` call.
fn emit_inline_predicate_guards(fb: &mut FunctionBuilder, rt: &RtCtx, slot: ClifValue) -> Block {
    use super::jit_layout::CONTEXT_ATTENTION_OFFSET;
    use super::jit_layout::{
        CONTEXT_DEPTH_OFFSET, CONTEXT_MAX_DEPTH_OFFSET, DISPATCH_DEBUG_FWD_OFFSET,
        DISPATCH_FUNCTION_EPOCH_OFFSET,
    };
    use neovm_value::forward::LISP_BOOL_FWD_VALUE_OFFSET;
    let flags = MemFlagsData::trusted();
    let slot_epoch_off = super::spec_slot::SPEC_SLOT_EPOCH_OFFSET;
    let miss = fb.create_block();
    let armed = fb.create_block();
    let vmctx = fb.use_var(rt.vmctx_var);
    let dispatch = super::jit_layout::emit_dispatch_cells_base(fb, vmctx);
    let epoch = fb.ins().load(
        types::I64,
        flags,
        dispatch,
        DISPATCH_FUNCTION_EPOCH_OFFSET as i32,
    );
    let armed_epoch = fb
        .ins()
        .load(types::I64, flags, slot, slot_epoch_off as i32);
    let epoch_ok = fb.ins().icmp(IntCC::Equal, epoch, armed_epoch);
    let attention = fb
        .ins()
        .uload32(flags, vmctx, CONTEXT_ATTENTION_OFFSET as i32);
    let attention = band_imm_p(
        fb,
        attention,
        i64::from(crate::emacs_core::eval::AttentionMask::INLINE_ENTRY.bits()),
    );
    // A JIT-only bake of a process address (the emitter is gated `!aot`).
    let async_addr = fb.ins().iconst(
        rt.ptr_ty,
        crate::emacs_core::eval::ASYNC_ATTENTION.addr() as i64,
    );
    let async_word = fb.ins().uload32(flags, async_addr, 0);
    // The `debug-on-next-call` cell: never null (an unresolved cell names a
    // stand-in that reads armed).
    let cell = fb
        .ins()
        .load(rt.ptr_ty, flags, dispatch, DISPATCH_DEBUG_FWD_OFFSET as i32);
    let debug = super::atomic_forward::load_bool(fb, cell, LISP_BOOL_FWD_VALUE_OFFSET);
    let depth = fb
        .ins()
        .load(types::I64, flags, vmctx, CONTEXT_DEPTH_OFFSET as i32);
    let max_depth = fb
        .ins()
        .load(types::I64, flags, vmctx, CONTEXT_MAX_DEPTH_OFFSET as i32);
    let at_limit = fb
        .ins()
        .icmp(IntCC::UnsignedGreaterThanOrEqual, depth, max_depth);
    // `icmp` yields i8; the other words are i64.
    let at_limit = fb.ins().uextend(types::I64, at_limit);
    let set = fb.ins().bor(attention, async_word);
    let set = fb.ins().bor(set, debug);
    let set = fb.ins().bor(set, at_limit);
    let clear = icmp_imm_p(fb, IntCC::Equal, set, 0);
    let ok = fb.ins().band(epoch_ok, clear);
    fb.ins().brif(ok, armed, &[], miss, &[]);
    fb.switch_to_block(armed);
    fb.seal_block(armed);
    miss
}

/// Whether a predicate site's kind has an inline lowering under the
/// current compile-time knobs. Consulted BEFORE the slot address is
/// materialized, so a disabled knob — and a kind with no inline lowering,
/// such as `fboundp` — emits no CLIF at all.
fn inline_pred_kind_on(kind: SpecCalleeKind) -> bool {
    match kind {
        SpecCalleeKind::PredTypeOf | SpecCalleeKind::PredClTypeOf => jit_inline_type_of_on(),
        SpecCalleeKind::PredSymbolWithPos
        | SpecCalleeKind::PredRecordp
        | SpecCalleeKind::PredAutoloadDoLoad => jit_inline_predicates_on(),
        _ => false,
    }
}

/// Lower `recordp` / `symbol-with-pos-p` at an armed JIT site: the shim's
/// whole hit path is the shared entry guards plus one pinned header word, so
/// the site answers without the C-ABI shim frame (26 Ir of entry+epilogue
/// and the kind dispatch) and without a call. `wanted` is the
/// [`VecLikeType`](neovm_value::tagged::header::VecLikeType) discriminant whose
/// presence is the answer: a veclike of that type answers `t`, every other
/// value — including every non-veclike, whose header must not be read —
/// answers `nil`.
///
/// OBSERVATION: the only heap word read is `VecLikeHeader::type_tag`. It is
/// written once by `VecLikeHeader::new` and never assigned again anywhere in
/// the crate (no writer exists), so a collection-read observation of it would
/// record a dependence no write can invalidate — the gate `veclike_type`
/// takes exists for mutable collection CONTENTS, and this read takes none.
/// The shipped inline `type-of` lowering (`emit_inline_record_type_of`)
/// reads the same header through the same `MemFlagsData::trusted()` load;
/// this follows that decision exactly. The argument keeps the object live
/// (`arg` is live across the site, and the inline path allocates, calls and
/// safepoints nowhere), so no collection or relocation can intervene between
/// the tag test and the load.
fn emit_inline_type_tag_predicate(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    slot: ClifValue,
    arg: ClifValue,
    wanted: u8,
) -> Option<(Block, Variable)> {
    use neovm_value::tagged::header::VecLikeHeader;
    let type_off = core::mem::offset_of!(VecLikeHeader, type_tag);
    let flags = MemFlagsData::trusted();
    let miss = emit_inline_predicate_guards(fb, rt, slot);
    // The guard branch is `miss`'s only incoming edge.
    fb.seal_block(miss);
    let merge = fb.create_block();
    let res = fb.declare_var(types::I64);
    // A non-veclike is not a record / symbol-with-pos (and has no header to
    // read): answer nil rather than taking the shim.
    let object_block = fb.create_block();
    let nil_block = fb.create_block();
    let veclike = has_veclike_tag(fb, arg);
    fb.ins().brif(veclike, object_block, &[], nil_block, &[]);
    fb.switch_to_block(object_block);
    fb.seal_block(object_block);
    let object = band_imm_p(fb, arg, !(TAG_MASK as i64));
    let type_tag = fb.ins().uload8(types::I64, flags, object, type_off as i32);
    let is_wanted = icmp_imm_p(fb, IntCC::Equal, type_tag, wanted as i64);
    let yes = fb.ins().iconst(types::I64, Value::T.bits() as i64);
    let no = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
    let answer = fb.ins().select(is_wanted, yes, no);
    fb.def_var(res, answer);
    fb.ins().jump(merge, &[]);
    fb.switch_to_block(nil_block);
    fb.seal_block(nil_block);
    let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
    fb.def_var(res, nil);
    fb.ins().jump(merge, &[]);
    fb.switch_to_block(miss);
    Some((merge, res))
}

/// Lower `autoload-do-load`'s identity fast path at an armed JIT site: a
/// FUNDEF that is not an `(autoload ...)` cons comes back as it is, with no
/// shim frame and no generic dispatch. An autoload object, and any car whose
/// classification depends on `symbols-with-pos-enabled` (a symbol-with-pos),
/// bounces to the shim unchanged — from there the existing
/// `STATUS_NEED_GENERIC` path performs the load with its frame and roots.
///
/// The mode-independent test: a non-cons is not an autoload object in either
/// mode; a cons whose car is a bare symbol other than `autoload` is not one
/// either; a bare `autoload` car is one in both modes. Only a symbol-with-pos
/// car is mode-dependent (`SymbolMode::Positioned` unwraps it), so it is the
/// one cons shape that takes the shim.
///
/// OBSERVATION: the cons car is a mutable word, read here without the
/// `cons_car` observe gate like every other JIT inline word read — the
/// shipped `Op::Car`/`Op::Cdr` lowering (`lower_car_cdr`) and `aref` slot
/// reads take the same `MemFlagsData::trusted()` load. The argument keeps
/// the cons live and the path runs no safepoint, so the word cannot move
/// under the read.
fn emit_inline_autoload_do_load(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    slot: ClifValue,
    arg: ClifValue,
) -> Option<(Block, Variable)> {
    use neovm_value::tagged::header::{ConsCell, VecLikeHeader};
    let type_off = core::mem::offset_of!(VecLikeHeader, type_tag);
    let car_off = ConsCell::CAR_OFFSET;
    let autoload_bits = crate::emacs_core::autoload::autoload_symbol_value_bits();
    let flags = MemFlagsData::trusted();
    let miss = emit_inline_predicate_guards(fb, rt, slot);
    let merge = fb.create_block();
    let res = fb.declare_var(types::I64);
    let car_block = fb.create_block();
    let answer = fb.create_block();
    let tag = band_imm_p(fb, arg, TAG_MASK as i64);
    let is_cons = icmp_imm_p(fb, IntCC::Equal, tag, TAG_CONS as i64);
    fb.ins().brif(is_cons, car_block, &[], answer, &[]);
    // The car decides: a bare `autoload` is an autoload object, a bare other
    // symbol is not, and a veclike may be a symbol-with-pos (mode-dependent).
    fb.switch_to_block(car_block);
    fb.seal_block(car_block);
    let object = band_imm_p(fb, arg, !(TAG_MASK as i64));
    let car = fb.ins().load(types::I64, flags, object, car_off as i32);
    let car_object = fb.create_block();
    let car_plain = fb.create_block();
    let car_veclike = has_veclike_tag(fb, car);
    fb.ins().brif(car_veclike, car_object, &[], car_plain, &[]);
    fb.switch_to_block(car_object);
    fb.seal_block(car_object);
    let car_ptr = band_imm_p(fb, car, !(TAG_MASK as i64));
    let car_type = fb.ins().uload8(types::I64, flags, car_ptr, type_off as i32);
    let car_with_pos = icmp_imm_p(
        fb,
        IntCC::Equal,
        car_type,
        neovm_value::tagged::header::VecLikeType::SymbolWithPos as u8 as i64,
    );
    fb.ins().brif(car_with_pos, miss, &[], answer, &[]);
    fb.switch_to_block(car_plain);
    fb.seal_block(car_plain);
    let autoload_car = icmp_imm_p(fb, IntCC::Equal, car, autoload_bits);
    fb.ins().brif(autoload_car, miss, &[], answer, &[]);
    // `answer`'s and `miss`'s last edges exist now.
    fb.seal_block(answer);
    fb.seal_block(miss);
    // The answer is the argument itself.
    fb.switch_to_block(answer);
    fb.def_var(res, arg);
    fb.ins().jump(merge, &[]);
    fb.switch_to_block(miss);
    Some((merge, res))
}

/// `emit_inline_aref` reads a record through `VectorObj`'s offsets.
const fn const_assert_vector_record_share_layout() {
    use neovm_value::tagged::header::{RecordObj, VectorObj};
    assert!(core::mem::offset_of!(VectorObj, data) == core::mem::offset_of!(RecordObj, data));
}

/// Lower a no-argument straight-line leaf body. Thin wrapper over [`lower_leaf`]
/// kept for the existing call sites/tests.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn lower_nullary_leaf(
    ops: &[Op],
    constants: &[Value],
) -> Result<CompiledLeaf, CompileError> {
    lower_leaf(ops, constants, 0)
}

/// Get MIR value `v` as a RAW (untagged) fixnum i64 for arithmetic. If `cval_raw`
/// marks it already raw (a prior fixnum arithmetic result or fixnum constant in
/// this block), use it directly — no re-guard, no re-untag (the unboxing fast
/// path: chained fixnum arithmetic stays raw). Otherwise a value is guarded
/// and untagged AT MOST ONCE per block: the guard is skipped when the type
/// fixpoint proved the value a fixnum (`proven_fixnum`, a block param the
/// loop carries as a `Bin`/`Unary` result on every edge — the baseline's
/// cross-block `known` set, per value rather than per slot because every
/// `MirValue` is block-local), and the untagged form is memoized in
/// `raw_twin`, so a second use (`(+ acc i)` then `(1+ i)`) reuses it.
///
/// The twin is NEVER written back into `cval`/`cval_raw`: the terminators
/// force-tag every edge arg, so an untagged param would be retagged on every
/// edge; the tagged form stays in `cval` and flows through an edge unchanged.
/// (`guard_fixnum`'s own `is_known_fixnum` still covers a retagged result.)
pub(crate) fn mir_as_raw(
    fb: &mut FunctionBuilder,
    cval: &[Option<ClifValue>],
    cval_raw: &[bool],
    raw_twin: &mut [Option<ClifValue>],
    proven_fixnum: &[bool],
    v: mir::MirValue,
    deopt: Block,
) -> Result<ClifValue, CompileError> {
    let i = v.0 as usize;
    let cv = cval[i].ok_or(CompileError::BadOperand)?;
    if cval_raw[i] {
        return Ok(cv);
    }
    if let Some(t) = raw_twin[i] {
        return Ok(t);
    }
    if !proven_fixnum[i] {
        guard_fixnum(fb, deopt, cv, &HashSet::new());
    }
    UNTAG_COUNT.with(|c| c.set(c.get() + 1));
    let t = sshr_imm_p(fb, cv, FIXNUM_SHIFT as i64);
    raw_twin[i] = Some(t);
    Ok(t)
}

/// Get MIR value `v` as a TAGGED `Value` (for boundaries: returns, predicates,
/// car/cdr, cross-block block args). Retags a raw fixnum; passes a tagged value
/// through unchanged.
pub(crate) fn mir_as_tagged(
    fb: &mut FunctionBuilder,
    cval: &[Option<ClifValue>],
    cval_raw: &[bool],
    v: mir::MirValue,
) -> Result<ClifValue, CompileError> {
    let i = v.0 as usize;
    let cv = cval[i].ok_or(CompileError::BadOperand)?;
    if cval_raw[i] {
        Ok(retag_fixnum(fb, cv))
    } else {
        Ok(cv)
    }
}

/// Force MIR value `v` to its TAGGED form IN PLACE (mutating `cval`/`cval_raw`),
/// returning the tagged value. Use before a call, an allocation, an edge or a
/// deopt snapshot: those are the points where a value reaches a GC-VISIBLE
/// STORE (the call-args slot, the root window, a cons cell, the spill buffer)
/// or a block boundary, and a raw i64 stored there would be traced as a
/// tagged pointer (a raw `3` has bits `0b011` == TAG_CONS -> a bogus rooted
/// cons -> UAF). The collector uses exact roots only, so a raw i64 that stays
/// in a register across a shim is invisible to it and needs nothing. Unlike
/// [`mir_as_tagged`] (which retags WITHOUT writing back), this clears the raw
/// mask so every LATER use and every deopt-framestate snapshot sees the
/// tagged form — no stale raw alias survives the safepoint. The MIR analogue
/// of the baseline's `stack_force_tagged`.
pub(crate) fn mir_force_tagged(
    fb: &mut FunctionBuilder,
    cval: &mut [Option<ClifValue>],
    cval_raw: &mut [bool],
    v: mir::MirValue,
) -> Result<ClifValue, CompileError> {
    let i = v.0 as usize;
    let cv = cval[i].ok_or(CompileError::BadOperand)?;
    if cval_raw[i] {
        let tagged = retag_fixnum(fb, cv);
        cval[i] = Some(tagged);
        cval_raw[i] = false;
        Ok(tagged)
    } else {
        Ok(cv)
    }
}

/// Root one live residual `v` (already tagged) across a GC safepoint, inlining
/// the `is_heap_object` tag test so a non-heap value (fixnum or symbol) skips
/// the `neovm_jit_gc_push` shim CALL entirely at run time.
///
/// Used for residuals whose MIR type is `Unknown`/`Any` — not provably
/// immediate (those skip the push at *compile* time, [`LispType::never_needs_gc_root`])
/// and not provably heap (those get an unconditional push,
/// [`LispType::provably_heap`]). Empirically most such residuals resolve to
/// fixnum accumulators or symbol arguments at run time, so the branch is
/// overwhelmingly not-taken and predicts well.
///
/// CORRECTNESS: the emitted test skips the push ONLY for values the tag layout
/// guarantees are non-heap. Every non-heap `Value` is either a fixnum
/// (`bits & FIXNUM_CHECK_MASK == FIXNUM_CHECK_VALUE`) or a symbol
/// (`bits & TAG_MASK == TAG_SYMBOL`) — nil/t are symbols, chars are fixnums —
/// while every heap tag (cons/string/veclike/float) satisfies NEITHER predicate.
/// So `!(is_fixnum | is_symbol)` is an exact, layout-anchored `is_heap_object`
/// and can never drop a live heap root (which under GC would be a
/// use-after-free). The shim additionally re-checks `is_heap_object`, so even
/// the unused tag `0b001` (never produced) would be handled safely if pushed.
/// Is lever 1 (the inlined `is_heap_object` residual-rooting tag test) enabled?
/// Default yes; `NEOVM_JIT_LEVER1=off` reverts residual rooting to the pre-lever-1
/// behavior — an UNCONDITIONAL `neovm_jit_gc_push` per residual, with no
/// compile-time non-heap-constant skip — so lever 1's per-call effect can be
/// A/B-measured against the old code in a SINGLE build (pair with a call-heavy
/// bench like `jit_bench_fib`, whose recursive-call residual is a fixnum that
/// lever 1 skips at run time). Cached once per process.
pub(crate) fn jit_lever1_on() -> bool {
    use std::sync::OnceLock;
    pub(crate) static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("NEOVM_JIT_LEVER1").as_deref() != Ok("off"))
}

/// Bracketing state for residual-root windows: `base == None` means the
/// site emitted no rooting at all (statically empty to-root set); otherwise
/// the frame-base `jit_root_stack_top` value loaded before the stores, which
/// the post-call helper writes back.
#[derive(Clone, Copy)]
pub(crate) struct CondRoots {
    pub(crate) base: Option<ClifValue>,
}

impl CondRoots {
    #[doc(hidden)]
    pub const NONE: Self = Self { base: None };
}

/// Compile-time byte offsets of the [`Context`] JIT root-window mirror fields
/// generated code reads/writes ((ptr, top, cap)).
pub(crate) fn ctx_rootwin_offsets() -> (i32, i32, i32) {
    (
        core::mem::offset_of!(Context, jit_root_stack_ptr) as i32,
        core::mem::offset_of!(Context, jit_root_stack_top) as i32,
        core::mem::offset_of!(Context, jit_root_stack_cap) as i32,
    )
}

/// Store `to_root` into the ctx residual-root window at `[top..top+N)` and
/// bump `top`, returning the saved frame base for the post-call restore.
///
/// This replaces the gc_save / gc_push_many / gc_restore shim trio (~3 calls
/// plus per-value pushes, measured at ~123 Ir/call with heap residuals): on
/// the non-grow path it is two field loads, one compare, N+1 stores and no
/// calls. `top` is invariant between sites (every site restores it), so the
/// fresh load here always sees the frame base; nested calls stack naturally.
/// Slots below the stack's length always hold valid tagged Values
/// (NIL-initialized, only ever overwritten by these tagged stores), so the
/// tracer's `0..top` walk never sees garbage and stale slots merely
/// over-retain, exactly like interpreter operand-stack residue.
pub(crate) fn emit_root_window_stores(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    to_root: &[ClifValue],
) -> ClifValue {
    debug_assert!(
        to_root
            .iter()
            .all(|&v| iconst_bits(fb, v) != Some(UNBOXED_FLOAT_TAG_WORD)),
        "an unboxed-float tag word must never be published as a root"
    );
    let (off_ptr, off_top, off_cap) = ctx_rootwin_offsets();
    let vmctx = fb.use_var(rt.vmctx_var);
    if let Some(h) = rt.rootwin {
        // Hoisted form (see `HoistedRootWin`): the capacity was checked at
        // entry for the largest window; only the buffer pointer can have
        // moved since (a nested grow), so reload it and store.
        if cfg!(debug_assertions) {
            // The invariant the hoist rests on: `top` is back at the frame
            // base whenever a site runs. Debug builds trap if it is not.
            let top = fb
                .ins()
                .load(types::I64, MemFlagsData::trusted(), vmctx, off_top);
            let moved = fb.ins().icmp(IntCC::NotEqual, top, h.base);
            fb.ins()
                .trapnz(moved, cranelift_codegen::ir::TrapCode::unwrap_user(3));
        }
        // Which slots already hold their value (see `RootWinCarry`).
        let (ptr, slot0) = ROOTWIN_CARRY.with(|c| {
            let mut stored = c.stored.borrow_mut();
            let mut counts = c.counts.get();
            let needs_store = to_root
                .iter()
                .enumerate()
                .any(|(i, &v)| stored.get(i).copied().flatten() != Some(v));
            let addr = needs_store.then(|| {
                let ptr = fb
                    .ins()
                    .load(rt.ptr_ty, MemFlagsData::trusted(), vmctx, off_ptr);
                (ptr, fb.ins().iadd(ptr, h.byte_off))
            });
            for (i, &v) in to_root.iter().enumerate() {
                if stored.get(i).copied().flatten() == Some(v) {
                    counts.note_elided();
                    continue;
                }
                let (_, slot0) = addr.expect("a differing slot implies the address");
                fb.ins()
                    .store(MemFlagsData::trusted(), v, slot0, (i * 8) as i32);
                counts.note_emitted();
                if stored.len() <= i {
                    stored.resize(i + 1, None);
                }
                stored[i] = Some(v);
            }
            // Slots at or above this site's count may be clobbered by the
            // nested activation during the call.
            stored.truncate(to_root.len());
            c.counts.set(counts);
            addr.unwrap_or((vmctx, vmctx))
        });
        let _ = (ptr, slot0);
        let need = iadd_imm_p(fb, h.base, to_root.len() as i64);
        fb.ins()
            .store(MemFlagsData::trusted(), need, vmctx, off_top);
        return h.base;
    }
    let base = fb
        .ins()
        .load(types::I64, MemFlagsData::trusted(), vmctx, off_top);
    let need = iadd_imm_p(fb, base, to_root.len() as i64);
    let cap = fb
        .ins()
        .load(types::I64, MemFlagsData::trusted(), vmctx, off_cap);
    let fits = fb.ins().icmp(IntCC::UnsignedLessThanOrEqual, need, cap);
    let grow_blk = fb.create_block();
    let store_blk = fb.create_block();
    fb.ins().brif(fits, store_blk, &[], grow_blk, &[]);
    fb.switch_to_block(grow_blk);
    fb.seal_block(grow_blk);
    super::cold_exits::mark_exit_cold(fb, grow_blk, super::cold_exits::ColdExit::Grow);
    let rootwin_grow = rt.refs.get(fb.func, Shim::RootwinGrow);
    fb.ins().call(rootwin_grow, &[vmctx, need]);
    fb.ins().jump(store_blk, &[]);
    fb.switch_to_block(store_blk);
    fb.seal_block(store_blk);
    // Re-load the (possibly regrown) buffer pointer AFTER the capacity gate.
    let ptr = fb
        .ins()
        .load(rt.ptr_ty, MemFlagsData::trusted(), vmctx, off_ptr);
    let byte_off = ishl_imm_p(fb, base, 3);
    let slot0 = fb.ins().iadd(ptr, byte_off);
    for (i, &v) in to_root.iter().enumerate() {
        fb.ins()
            .store(MemFlagsData::trusted(), v, slot0, (i * 8) as i32);
    }
    fb.ins()
        .store(MemFlagsData::trusted(), need, vmctx, off_top);
    base
}

pub(crate) fn emit_cond_residual_roots_pre(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    values: &[ClifValue],
) -> CondRoots {
    let on = jit_lever1_on();
    let mut to_root: Vec<ClifValue> = Vec::with_capacity(values.len());
    for &v in values {
        // A provably non-heap immediate needs no root: a constant, or a value
        // the SSA shows is `(x << >=2) | 0b10` — a tagged fixnum, never a
        // pointer (`is_known_fixnum`, the same proof the guard elision uses).
        if on && (is_nonheap_const(fb, v) || is_known_fixnum(fb, v)) {
            continue;
        }
        to_root.push(v);
    }
    if to_root.is_empty() {
        // This site stores nothing, yet its shim may run a nested activation
        // with `top` at the frame base, which can overwrite EVERY slot: the
        // record must be truncated to this site's count, zero (`RootWinCarry`).
        rootwin_carry_reset();
        return CondRoots::NONE;
    }
    CondRoots {
        base: Some(emit_root_window_stores(fb, rt, &to_root)),
    }
}

pub(crate) fn emit_cond_residual_roots_post(fb: &mut FunctionBuilder, rt: &RtCtx, cr: CondRoots) {
    let Some(base) = cr.base else {
        return;
    };
    // Pop the site's residual window: top back to the frame base.
    let (_, off_top, _) = ctx_rootwin_offsets();
    let vmctx = fb.use_var(rt.vmctx_var);
    fb.ins()
        .store(MemFlagsData::trusted(), base, vmctx, off_top);
}

/// The deopt landing block for a guard-emitting MIR inst. In a CALL-BEARING body
/// (`precise`), every guard gets a fresh PER-SITE STATUS_DEOPT_AT block capturing
/// the inst's pre-op operand stack from `inst.pre_stack` (snapshotted EAGERLY
/// through `cval`/`cval_raw`, because a later call force-tags residual slots and
/// would otherwise corrupt a pre-call guard's raw mask) — NEVER rerun-from-start,
/// which would re-execute a call's side effect (the loop-back-edge hole the
/// adversarial critique caught). In a pure body it is the shared rerun-from-start
/// block (STATUS_DEOPT), created lazily.
/// `NEOVM_JIT_MIR_OPAQUE=0`/`off`: refuse every shim-lowered op in the MIR
/// tier (the pre-adapter behaviour — the single-build A/B for the port).
pub(crate) fn mir_opaque_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("NEOVM_JIT_MIR_OPAQUE").as_deref(),
            Ok("0") | Ok("off")
        )
    })
}

/// The variant name of a bytecode op (`VarRef(3)` -> `VarRef`), the key the
/// MIR bail census groups by.
fn op_variant_name(op: &Op) -> String {
    let name = format!("{op:?}");
    name.split(['(', '{', ' '])
        .next()
        .unwrap_or("?")
        .to_string()
}

/// Lower one shim-using MIR instruction through the BASELINE's per-op emitter
/// (`lower_simple_op`): the adapter that lets an `Opaque` op — a variable
/// read/write, a builtin, a list op — stay in the MIR tier instead of bailing
/// the whole body to the baseline.
///
/// The emitters work on an ad-hoc operand stack of tagged CLIF values:
///
/// * A SAFEPOINT op (`MirOp::Opaque`) sees the full pre-op stack
///   (`inst.pre_stack`, the accurate framestate), force-tagged with write-back
///   so no raw alias survives the shim call; the emitter pops its operands off
///   the top (which `build_mir` guarantees are the op's `args`, checked here),
///   roots the residual below them across the call, and its status branch
///   lands in the shared `signal_exit`. `precise` is on for such a body, so a
///   later guard deopts at its own pc — never rerun-from-start past the op's
///   side effect.
/// * A NON-safepoint op (`Eq`, `symbolp`/`integerp`/`numberp`: context-free
///   shims that never allocate, GC or signal) sees ONLY its operands, as
///   tagged copies without write-back, so a raw accumulator stays raw and an
///   INLINED predicate (whose `pre_stack` is the call site's) reads the right
///   operand.
///
/// No adapter-reachable arm queues a deopt or a handler dispatch (asserted).
/// Ordinary call sites share the baseline's guarded shims; inline arithmetic
/// remains outside this adapter. A MIR leaf has no handlers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_mir_inst_via_baseline(
    fb: &mut FunctionBuilder,
    inst: &mir::MirInst,
    op: &Op,
    m: &mir::MirFunction,
    cval: &mut [Option<ClifValue>],
    cval_raw: &mut [bool],
    cons_repl: &[Option<(mir::MirValue, mir::MirValue)>],
    rt: &RtCtx,
    pending: &mut Vec<PendingDeopt>,
    signal_exit: &mut Option<Block>,
    reloc_base: Option<ClifValue>,
    reloc_index: &std::collections::HashMap<usize, u32>,
    aot: bool,
    max_call_args: usize,
    spec: Option<(u32, u64, i64, usize, SpecCalleeKind)>,
    // The op is its block's last and the block returns its result
    // (`tail_call_dead_residuals` decides whether the residual may go
    // unrooted).
    returns_result: bool,
) -> Result<(), CompileError> {
    use mir::MirOp;
    let bail = |key: String| {
        super::super::stats::record_mir_bail(key);
        Err(CompileError::UnsupportedOp("mir-pure-shim-op"))
    };
    if !mir_opaque_enabled() {
        return bail(format!("opaque:{}", op_variant_name(op)));
    }
    if spec.is_some_and(|(_, _, _, _, kind)| {
        aot || matches!(kind, SpecCalleeKind::ArithIntrinsic { .. })
    }) {
        return bail("adapter:unqualified-call-spec".to_string());
    }
    // A bind/unwind frame needs `has_binds` on the leaf and the native entry's
    // bind-frame arming (`invoke_native`); the MIR leaf has neither.
    if matches!(
        op,
        Op::VarBind(_)
            | Op::Unbind(_)
            | Op::SaveCurrentBuffer
            | Op::SaveExcursion
            | Op::SaveRestriction
            | Op::UnwindProtectPop
    ) {
        return bail(format!("opaque-bind:{}", op_variant_name(op)));
    }
    // An op-symbol operand bakes a session SymId; the AOT reloc collector walks
    // only `MirOp::Const`, so such a body is not cross-session portable.
    if aot
        && matches!(
            op,
            Op::VarRef(_)
                | Op::VarSet(_)
                | Op::VarBind(_)
                | Op::CallBuiltin(..)
                | Op::CallBuiltinSym(..)
        )
    {
        return bail(format!("aot-opsym:{}", op_variant_name(op)));
    }
    let (needs, delta) = super::simple_effect(op)?;
    let produces = needs as i64 + delta;
    debug_assert!((0..=1).contains(&produces), "one result at most: {op:?}");
    // The MIR tier rejects Float-site bodies (`gate:float-site`), and the
    // adapter never lowers arithmetic, so no flonum is ever produced here.
    debug_assert!(
        !matches!(op, Op::Add | Op::Sub | Op::Mul | Op::Div),
        "the adapter is never handed an arithmetic op: {op:?}"
    );
    let args: Vec<mir::MirValue> = match &inst.op {
        MirOp::Opaque { args, .. } => args.clone(),
        MirOp::Eq(a, b) => vec![*a, *b],
        MirOp::Pred(_, a) => vec![*a],
        other => unreachable!("not an adapter op: {other:?}"),
    };
    debug_assert_eq!(
        args.len(),
        needs,
        "operand count follows simple_effect: {op:?}"
    );
    // `NEOVM_JIT_LEAF_EFFECTS` (JIT only): a leaf call is no safepoint, so
    // the values live across it keep their representation and roots.
    let safepoint = matches!(inst.op, MirOp::Opaque { .. })
        && !(!aot
            && super::jit_leaf_effects_on()
            && super::calls::opcode_site_is_leaf_call(op, aot));
    debug_assert!(
        !safepoint || needs <= max_call_args,
        "the call-args slot ({max_call_args} words) holds this op's {needs} operands: {op:?}"
    );
    let mut stack: Vec<ClifValue> = if safepoint {
        let base = inst.pre_stack.len();
        if base < needs || inst.pre_stack[base - needs..] != args[..] {
            // Only an inlined Opaque could reach here (its pre_stack is the
            // call site's), and `callee_inlinable` admits none: a tripwire.
            return bail("adapter:operand-mismatch".to_string());
        }
        // A tail call's residual is dead (a MIR leaf has no handlers): the
        // emitter sees only the call's own operands, so it roots nothing.
        let dead = tail_call_dead_residuals(
            op,
            returns_result.then_some(&Op::Return),
            false,
            spec.map(|(_, _, _, _, kind)| kind),
            base,
        )
        .unwrap_or(0);
        let mut v = Vec::with_capacity(base - dead);
        for &pv in &inst.pre_stack[dead..] {
            debug_assert!(
                cons_repl[pv.0 as usize].is_none(),
                "no elided cons in an Opaque body's framestate"
            );
            v.push(mir_force_tagged(fb, cval, cval_raw, pv)?);
        }
        v
    } else {
        let mut v = Vec::with_capacity(needs);
        for &a in &args {
            v.push(mir_as_tagged(fb, cval, cval_raw, a)?);
        }
        v
    };
    let base_len = stack.len();
    // Everything is tagged already, so the emitter's own retag pass is a no-op.
    let mut reps: Vec<SlotRep> = vec![SlotRep::Tagged; base_len];
    let mut dispatch: Vec<PendingDispatch> = Vec::new();
    let deopts_before = pending.len();
    let revalidations_before = release_revalidations_emitted();
    lower_simple_op(
        fb,
        inst.pc,
        pending,
        signal_exit,
        &m.constants,
        &mut stack,
        &mut reps,
        Some(rt),
        &[],
        &mut dispatch,
        spec.or_else(|| {
            super::named_builtin_call(op).map(|call| {
                // CBSym uses only the kind and the op's symbol. No epoch slot or
                // expected callee is needed, identically to the baseline/AOT path.
                (0, 0, 0, 0, call.kind)
            })
        }),
        op,
        &HashSet::new(),
        reloc_base,
        reloc_index,
        aot,
        None,
        None,
        0,
        None,
    )?;
    debug_assert!(
        dispatch.is_empty(),
        "a MIR leaf has no handlers to dispatch to"
    );
    // A call-bearing arm's STATUS_OK continuation revalidates the leaf's
    // inline dependencies (the release-point rule): that emission queues one
    // precise-deopt site, materialized by the leaf-end `emit_pending_deopts`
    // drain like every other MIR deopt. The invariant stays closed — an arm
    // may queue ONLY the deopts its own revalidations created, so any other
    // arm leaking an unaccounted deopt still trips here.
    debug_assert_eq!(
        pending.len(),
        deopts_before
            + release_revalidations_emitted().saturating_sub(revalidations_before) as usize,
        "an adapter-reachable arm queues only its own release-revalidation deopts"
    );
    debug_assert_eq!(
        stack.len() as i64,
        base_len as i64 - needs as i64 + produces,
        "the emitter's stack effect is simple_effect's: {op:?}"
    );
    let r = inst.result.0 as usize;
    if produces == 1 {
        cval[r] = stack.pop();
        cval_raw[r] = false;
        let result_rep = reps.pop();
        debug_assert!(
            matches!(result_rep, None | Some(SlotRep::Tagged)),
            "results are tagged"
        );
    }
    Ok(())
}

/// How an inlined call site can re-enter Lisp — decided where the site is
/// lowered, and the gate for the green inline-entry guard: only the
/// may-reenter class has a guard to emit.
#[derive(Clone, Copy, Debug)]
pub(crate) enum InlineSiteReentry {
    /// The fast path cannot run Lisp or release the Baton: pure native
    /// arithmetic (LEVEL-B `logand`/`logior`/`logxor`/`lognot`/`mod`),
    /// machine ops over values already in registers. Cannot call Lisp, grow
    /// eval depth, allocate or serve attention at the site, so it emits NO
    /// guard: quit/throw-on-input/async attention ride the back-edge poll at
    /// GNU's own `quitcounter` cadence (`neovm_jit_backedge`, called every
    /// 255 backward jumps), and epoch, debugger and depth revalidate after
    /// every release point (the return-side compare) or at leaf entry (the
    /// callee's fset evicts the leaf via `inline_deps`). GNU bytecode checks
    /// nothing per inlined site either — it inlines nothing.
    ///
    /// Derived from the effect vocabulary (`effect_reentry`), never from a
    /// hand list here; signaling (`mod`'s `arith-error`) leaves compiled
    /// code through the slow path, so it does not make the site re-entrant.
    FastPathCannotReenter,
    /// An original call boundary whose inlined lowering can (re-)enter Lisp:
    /// an inlined function entry (`MirOp::InlineEntry`), or a retained Subr
    /// call lowered to a native payload (opt sqrt). The boundary's skipped
    /// call would have polled quit, resolved the callee, armed the debugger
    /// and checked depth — including after a yield or first thread
    /// admission; the guard stands in for all of them.
    MayReenter { epoch: u64 },
}

impl InlineSiteReentry {
    /// The green guard this site owes. `None` exactly for the
    /// call-free class, so an intrinsic site has no argument to hand
    /// [`emit_mir_inline_entry_guard`] and cannot call it by accident: a
    /// re-added guard must first claim `MayReenter { epoch }` here.
    #[doc(hidden)]
    pub fn entry_guard(self) -> Option<InlineEntryGuard> {
        match self {
            Self::FastPathCannotReenter => None,
            Self::MayReenter { epoch } => Some(InlineEntryGuard { epoch }),
        }
    }
}

/// Whether an inlined native intrinsic named `name` is call-free
/// (`InlineSiteReentry::FastPathCannotReenter`) per the effect vocabulary —
/// the gate for baking it as machine ops. A name the vocabulary does not
/// classify as call-free keeps the call: the shim revalidates by
/// construction, so the classification can never manufacture a stale inline.
pub(crate) fn intrinsic_fast_path_is_call_free(name: &str) -> bool {
    matches!(
        crate::emacs_core::subr::effect_reentry::fast_path_reentry(name),
        crate::emacs_core::subr::effect_reentry::FastPathReentry::CannotReenter
    )
}

/// The green inline-entry guard's argument: the global function epoch the
/// leaf baked its inline facts at. Only [`InlineSiteReentry::entry_guard`]
/// constructs one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InlineEntryGuard {
    epoch: u64,
}

/// An inlined call in a reentrant body must observe state changed by the
/// preceding callback or service poll. These loads are deliberately mutable:
/// they cannot be forwarded across a call. Failure resumes the original call,
/// where the interpreter handles redefinition, debugging, quit and depth.
pub(crate) fn emit_mir_inline_entry_guard(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    guard: InlineEntryGuard,
    deopt: Block,
) -> Result<(), CompileError> {
    use super::jit_layout::CONTEXT_ATTENTION_OFFSET;
    use super::jit_layout::{DISPATCH_DEBUG_FWD_OFFSET, DISPATCH_FUNCTION_EPOCH_OFFSET};
    use neovm_value::forward::LISP_BOOL_FWD_VALUE_OFFSET;
    let flags = MemFlagsData::trusted();
    let vmctx = fb.use_var(rt.vmctx_var);
    let dispatch = super::jit_layout::emit_dispatch_cells_base(fb, vmctx);
    let current = fb.ins().load(
        types::I64,
        flags,
        dispatch,
        DISPATCH_FUNCTION_EPOCH_OFFSET as i32,
    );
    let epoch_ok = icmp_imm_p(fb, IntCC::Equal, current, guard.epoch as i64);
    // `quit-flag`, a bound `throw-on-input` and active compiler overrides.
    let attention = fb
        .ins()
        .uload32(flags, vmctx, CONTEXT_ATTENTION_OFFSET as i32);
    let attention = band_imm_p(
        fb,
        attention,
        i64::from(crate::emacs_core::eval::AttentionMask::INLINE_ENTRY.bits()),
    );
    // The asynchronous sources, one word; a JIT-only bake (this guard refuses
    // AOT, see its caller's `aot-inline-epoch`).
    let async_addr = fb.ins().iconst(
        rt.ptr_ty,
        crate::emacs_core::eval::ASYNC_ATTENTION.addr() as i64,
    );
    let async_word = fb.ins().uload32(flags, async_addr, 0);
    // Never null; an unresolved cell names a stand-in that reads armed.
    let cell = fb
        .ins()
        .load(rt.ptr_ty, flags, dispatch, DISPATCH_DEBUG_FWD_OFFSET as i32);
    let debug = super::atomic_forward::load_bool(fb, cell, LISP_BOOL_FWD_VALUE_OFFSET);
    let depth = fb.ins().load(
        rt.ptr_ty,
        flags,
        vmctx,
        super::jit_layout::CONTEXT_DEPTH_OFFSET as i32,
    );
    let max_depth = fb.ins().load(
        rt.ptr_ty,
        flags,
        vmctx,
        super::jit_layout::CONTEXT_MAX_DEPTH_OFFSET as i32,
    );
    let depth_ok = fb.ins().icmp(IntCC::UnsignedLessThan, depth, max_depth);
    debug_assert_eq!(Value::NIL.bits(), 0);
    let set = fb.ins().bor(attention, async_word);
    let set = fb.ins().bor(set, debug);
    let clear = icmp_imm_p(fb, IntCC::Equal, set, 0);
    let valid = fb.ins().band(epoch_ok, clear);
    let valid = fb.ins().band(valid, depth_ok);
    emit_guard(fb, deopt, valid);
    Ok(())
}

/// Emit the release-point revalidation: ONE compare of the leaf's baked
/// function epoch against the current one (the owner admission header —
/// refreshed from canonical cells by every returning park
/// `green/switch.rs` and by every same-thread write retirement
/// `world.rs`), branching to `deopt` on a move. Emitted only in leaves
/// that baked a redefinable definition (`RtCtx::release_epoch`: machine-op
/// intrinsics, fused named regions, MIR-inlined callees), at the return of
/// every MayReenter call, at every handler landing pad, and at the
/// back-edge poll's slow-path return. No per-inline-site checks: the
/// interpreter resume resolves through the symbol, so pickup is GNU-exact.
pub(crate) fn emit_release_revalidation(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    epoch: u64,
    deopt: Block,
) {
    use super::jit_layout::{DISPATCH_FUNCTION_EPOCH_OFFSET, emit_dispatch_cells_base};
    #[cfg(debug_assertions)]
    RELEASE_REVALIDATION_EMITTED.with(|c| c.set(c.get() + 1));
    let flags = MemFlagsData::trusted();
    let vmctx = fb.use_var(rt.vmctx_var);
    let dispatch = emit_dispatch_cells_base(fb, vmctx);
    let current = fb.ins().load(
        types::I64,
        flags,
        dispatch,
        DISPATCH_FUNCTION_EPOCH_OFFSET as i32,
    );
    let valid = icmp_imm_p(fb, IntCC::Equal, current, epoch as i64);
    emit_guard(fb, deopt, valid);
}

// Release-point revalidation emissions across every leaf compiled on this
// thread (debug builds only): the shape gate's measure and the accounted
// adapter assert's delta. THREAD-LOCAL on purpose: compilation can run on
// several threads at once, and the assert must not attribute another
// thread's emission to this op's lowering. A leaf's expected count is one
// per EMITTED call site plus one per emitted back-edge poll in a leaf that
// baked a redefinable definition — and nothing anywhere else, so an inlined
// intrinsic site (`FastPathCannotReenter`), a dependency-free loop, or a
// HOF-only leaf (callbacks are call-free by admission; the map activation
// is GNU-exact in continuation) contributes zero.
#[cfg(debug_assertions)]
thread_local! {
    static RELEASE_REVALIDATION_EMITTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The counter above; `0` in release builds, where nothing bumps it (the
/// consumers are debug-only measurements and the accounted adapter assert,
/// whose branch is constant-false without debug assertions).
#[cfg(debug_assertions)]
pub(crate) fn release_revalidations_emitted() -> u64 {
    RELEASE_REVALIDATION_EMITTED.with(std::cell::Cell::get)
}

#[cfg(not(debug_assertions))]
pub(crate) fn release_revalidations_emitted() -> u64 {
    0
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mir_deopt_block(
    fb: &mut FunctionBuilder,
    precise: bool,
    inst: &mir::MirInst,
    cval: &[Option<ClifValue>],
    cval_raw: &[bool],
    cons_repl: &[Option<(mir::MirValue, mir::MirValue)>],
    rt: Option<&RtCtx>,
    shared: &mut Option<Block>,
    pending: &mut Vec<PendingDeopt>,
) -> Result<Block, CompileError> {
    if precise {
        let mut stack = Vec::with_capacity(inst.pre_stack.len());
        let mut reps = Vec::with_capacity(inst.pre_stack.len());
        let mut cons_rebuilds: Vec<ConsReconstruction> = Vec::new();
        let mut rebuilt: Option<HashMap<mir::MirValue, usize>> = None;
        for (slot, &v) in inst.pre_stack.iter().enumerate() {
            if let Some((car, cdr)) = cons_repl[v.0 as usize] {
                let value = |v: mir::MirValue| -> Result<(ClifValue, bool), CompileError> {
                    Ok((
                        cval[v.0 as usize].ok_or(CompileError::BadOperand)?,
                        cval_raw[v.0 as usize],
                    ))
                };
                let car = value(car)?;
                let cdr = value(cdr)?;
                // This placeholder is replaced before spilling. Repeated
                // references to the same virtual cons must get ONE object.
                stack.push(car.0);
                reps.push(SlotRep::Tagged);
                let rebuilt = rebuilt.get_or_insert_with(HashMap::new);
                if let Some(&i) = rebuilt.get(&v) {
                    cons_rebuilds[i].slots.push(slot);
                } else {
                    rebuilt.insert(v, cons_rebuilds.len());
                    cons_rebuilds.push(ConsReconstruction {
                        slots: vec![slot],
                        car,
                        cdr,
                        allocator: rt
                            .ok_or(CompileError::UnsupportedOp("mir-cons-deopt-no-rt"))?
                            .refs
                            .get(fb.func, Shim::Cons),
                    });
                }
            } else {
                stack.push(cval[v.0 as usize].ok_or(CompileError::BadOperand)?);
                reps.push(SlotRep::raw_if(cval_raw[v.0 as usize]));
            }
        }
        let block = deopt_site(fb, inst.pc, 0, &stack, &reps, pending);
        let site = pending.last_mut().expect("deopt_site queues one site");
        debug_assert!(site.region.is_none(), "MIR carries its own call framestate");
        site.cons_rebuilds = cons_rebuilds;
        Ok(block)
    } else {
        Ok(*shared.get_or_insert_with(|| fb.create_block()))
    }
}

/// Raw fixnum add/sub: operands and result are untagged i64 (no untag/retag), with
/// the interpreter's fixnum-range check (deopt on overflow). The unboxed analogue
/// of [`lower_fixnum_binop`].
pub(crate) fn raw_fixnum_addsub(
    fb: &mut FunctionBuilder,
    deopt: Block,
    is_sub: bool,
    av: ClifValue,
    bv: ClifValue,
) -> ClifValue {
    let res = if is_sub {
        fb.ins().isub(av, bv)
    } else {
        fb.ins().iadd(av, bv)
    };
    // A signed 62-bit payload fits iff its upper three bits are all equal:
    // arithmetic res >> 61 is -1 or 0. Biasing by one makes that a single
    // unsigned comparison, without loading both fixnum bounds. The result
    // stays raw for subsequent arithmetic and the existing deopt snapshot.
    let high = sshr_imm_p(fb, res, (i64::BITS - FIXNUM_SHIFT - 1) as i64);
    let biased = iadd_imm_p(fb, high, 1);
    let in_range = icmp_imm_p(fb, IntCC::UnsignedLessThanOrEqual, biased, 1);
    emit_guard(fb, deopt, in_range);
    res
}

/// Raw fixnum 1+/1-/negate: untagged in, untagged out, with the interpreter's
/// boundary check (deopt on the single out-of-range input). Unboxed analogue of
/// [`lower_fixnum_unop`].
pub(crate) fn raw_fixnum_unop(
    fb: &mut FunctionBuilder,
    deopt: Block,
    kind: UnaryKind,
    av: ClifValue,
) -> ClifValue {
    let bound = match kind {
        UnaryKind::Add1 => Value::MOST_POSITIVE_FIXNUM,
        UnaryKind::Sub1 | UnaryKind::Negate => Value::MOST_NEGATIVE_FIXNUM,
    };
    let in_range = icmp_imm_p(fb, IntCC::NotEqual, av, bound);
    emit_guard(fb, deopt, in_range);
    match kind {
        UnaryKind::Add1 => iadd_imm_p(fb, av, 1),
        UnaryKind::Sub1 => iadd_imm_p(fb, av, -1),
        UnaryKind::Negate => fb.ins().ineg(av),
    }
}

/// Raw fixnum `*`: untagged in/out, widen to i128 for the product + the
/// interpreter's fixnum-range check (deopt on overflow). Unboxed analogue of
/// [`lower_fixnum_mul`].
pub(crate) fn raw_fixnum_mul(
    fb: &mut FunctionBuilder,
    deopt: Block,
    av: ClifValue,
    bv: ClifValue,
) -> ClifValue {
    let a128 = fb.ins().sextend(types::I128, av);
    let b128 = fb.ins().sextend(types::I128, bv);
    let prod = fb.ins().imul(a128, b128);
    let lo = fb.ins().iconst(types::I64, Value::MOST_NEGATIVE_FIXNUM);
    let hi = fb.ins().iconst(types::I64, Value::MOST_POSITIVE_FIXNUM);
    let lo128 = fb.ins().sextend(types::I128, lo);
    let hi128 = fb.ins().sextend(types::I128, hi);
    let ge = fb.ins().icmp(IntCC::SignedGreaterThanOrEqual, prod, lo128);
    let le = fb.ins().icmp(IntCC::SignedLessThanOrEqual, prod, hi128);
    let in_range = fb.ins().band(ge, le);
    emit_guard(fb, deopt, in_range);
    fb.ins().ireduce(types::I64, prod)
}

/// Raw fixnum `/`/`%`: untagged in/out. Deopts on a zero divisor (interpreter
/// signals arith-error). Operands are <= 61-bit so `sdiv`/`srem` cannot trap.
/// For `/`, the only out-of-fixnum-range result is MOST_NEGATIVE_FIXNUM / -1 (a
/// wrap in the interpreter); deopt on it for parity rather than keep an
/// out-of-range raw value (`%` is always in range). Unboxed analogue of
/// [`lower_fixnum_divrem`].
pub(crate) fn raw_fixnum_divrem(
    fb: &mut FunctionBuilder,
    deopt: Block,
    is_rem: bool,
    av: ClifValue,
    bv: ClifValue,
) -> ClifValue {
    let nonzero = icmp_imm_p(fb, IntCC::NotEqual, bv, 0);
    emit_guard(fb, deopt, nonzero);
    if is_rem {
        fb.ins().srem(av, bv)
    } else {
        let res = fb.ins().sdiv(av, bv);
        let ge = icmp_imm_p(
            fb,
            IntCC::SignedGreaterThanOrEqual,
            res,
            Value::MOST_NEGATIVE_FIXNUM,
        );
        let le = icmp_imm_p(
            fb,
            IntCC::SignedLessThanOrEqual,
            res,
            Value::MOST_POSITIVE_FIXNUM,
        );
        let in_range = fb.ins().band(ge, le);
        emit_guard(fb, deopt, in_range);
        res
    }
}

/// Raw fixnum `max`/`min`: untagged in/out, a branchless `select` of the two
/// already-range-valid operands (no overflow, no deopt of its own).
pub(crate) fn raw_fixnum_maxmin(
    fb: &mut FunctionBuilder,
    is_min: bool,
    av: ClifValue,
    bv: ClifValue,
) -> ClifValue {
    let cc = if is_min {
        IntCC::SignedLessThan
    } else {
        IntCC::SignedGreaterThan
    };
    let cond = fb.ins().icmp(cc, av, bv);
    fb.ins().select(cond, av, bv)
}

/// What a MIR leaf needs from the lowering, decided once from the MIR and
/// shared by the JIT wrapper ([`lower_mir_with_plan`]), the AOT wrapper
/// (`aot::define_leaf_into_module`) and the tier gate — one set of facts, so
/// the descriptor a `.so` carries, the deopt buffers a leaf is given and the
/// code emitted for it can never disagree.
pub(crate) struct MirLeafPlan {
    /// Any [`mir::MirOp::Opaque`] — an op lowered through the baseline's
    /// shim-calling emitters (a call, a variable op, a builtin, ...).
    #[cfg(test)]
    pub(crate) has_opaque: bool,
    /// A call without a qualified shared specialization. These bodies retain
    /// the baseline tier; Apply and inline arithmetic remain unqualified.
    pub(crate) has_generic_call: bool,
    /// An opaque op without a shared ordinary-call or read-only named-builtin
    /// fast path. Other adapter families retain conservative loop admission.
    /// Ordinary calls and all generic fallbacks retain their full effects.
    pub(crate) has_unqualified_adapter: bool,
    pub(crate) has_named_builtin: bool,
    /// Stable JIT-only call state. The plan owns slots while code is emitted;
    /// the leaf takes ownership before any baked pointer can be executed.
    spec_sites: HashMap<usize, super::SpecSite>,
    spec_slots: Box<[super::SpecSlot]>,
    /// A loop (an edge to a block at or before its source).
    pub(crate) has_backedge: bool,
    /// Every guard deopts PRECISELY (`STATUS_DEOPT_AT`), never rerun-from-
    /// start: the baseline's own rule for any body with a status-shim site.
    /// `= has_opaque || has_backedge`: a loop poll can run post-gc-hook, so
    /// even an otherwise pure loop must not replay its work after a poll.
    pub(crate) precise: bool,
    /// The body needs vmctx + the shim scaffolding (`RtCtx`).
    pub(crate) needs_rt: bool,
    /// Block-local cons scalar replacement. Precise exits reconstruct virtual
    /// pairs; opaque safepoints and outgoing edges retain real stack values.
    pub(crate) cons_repl: Vec<Option<(mir::MirValue, mir::MirValue)>>,
    /// Words the call-args scratch slot must hold: the widest operand set any
    /// `Opaque` marshals (the baseline's arms store `needs` words at `i*8`).
    pub(crate) max_call_args: usize,
    /// The deepest pre-op operand stack: the precise-deopt spill size, and
    /// the widest residual any rooting site can need.
    pub(crate) max_depth: usize,
    /// `Opaque` ops whose emitter roots a residual in the Context root window
    /// (the baseline's `is_rooting_site_op`): calls, variable ops, builtins,
    /// list ops. A `Cons` is not one (its shim is context-free), though its
    /// inline allocation reads the heap through the vmctx
    /// (`heap_inline::emit_inline_cons`; `CompiledLeaf::needs_vmctx`).
    pub(crate) rooting_sites: usize,
    /// An `Opaque` op that can run Lisp: the entry gets the native-stack
    /// guard (`compile::stack_guard`).
    pub(crate) stack_guard: bool,
}

/// Which `Op::Call`/`Apply`/`CallBuiltinSym` a body still has after inlining
/// (`gate:generic-call`'s census key), or `""`.
pub(crate) fn mir_generic_call_kinds(m: &mir::MirFunction) -> String {
    use mir::MirOp;
    let mut kinds: Vec<&str> = m
        .blocks
        .iter()
        .flat_map(|b| b.insts.iter())
        .filter_map(|i| match &i.op {
            MirOp::Opaque {
                op: Op::Call(_), ..
            } => Some("call"),
            MirOp::Opaque {
                op: Op::Apply(_), ..
            } => Some("apply"),
            MirOp::Opaque {
                op: Op::CallBuiltinSym(..),
                ..
            } => Some("cbsym"),
            _ => None,
        })
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    kinds.join("+")
}

/// The adapter op that keeps a looping body out of the MIR tier
/// (`gate:loop-opaque`'s census key): the first one in a block a back edge
/// can reach, by variant name.
pub(crate) fn mir_loop_adapter_op(m: &mir::MirFunction) -> String {
    use mir::MirOp;
    let loop_head = m
        .blocks
        .iter()
        .filter_map(|b| {
            mir::successor_edges(&b.term)
                .map(|(t, _)| m.blocks[t.0 as usize].bytecode_pc)
                .filter(|&pc| pc <= b.bytecode_pc)
                .min()
        })
        .min();
    let Some(head) = loop_head else {
        return String::new();
    };
    m.blocks
        .iter()
        .filter(|b| b.bytecode_pc >= head)
        .flat_map(|b| b.insts.iter())
        .find_map(|i| match &i.op {
            MirOp::Opaque { op, .. } => Some(op_variant_name(op)),
            MirOp::Eq(..) => Some("Eq".to_string()),
            MirOp::Pred(
                mir::PredKind::Symbolp | mir::PredKind::Integerp | mir::PredKind::Numberp,
                _,
            ) => Some("Pred".to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

/// Decide a MIR leaf's [`MirLeafPlan`].
pub(crate) fn plan_mir_leaf(m: &mir::MirFunction) -> MirLeafPlan {
    plan_mir_leaf_with_spec(m, HashMap::new(), Box::from([]))
}

/// Reuse the baseline's site selection on the original bytecode. Inlining
/// only splices pure callees, so every remaining Opaque Call keeps its original
/// pc. The emitter still independently proves/checks the actual callee value.
pub(super) fn plan_mir_leaf_for_jit(
    m: &mir::MirFunction,
    ops: &[Op],
    obarray: Option<&Obarray>,
) -> MirLeafPlan {
    let calls: HashSet<usize> = m
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter_map(|i| {
            matches!(
                i.op,
                mir::MirOp::Opaque {
                    op: Op::Call(_),
                    ..
                }
            )
            .then_some(i.pc)
        })
        .collect();
    let Some(ob) = obarray.filter(|_| !calls.is_empty()) else {
        return plan_mir_leaf(m);
    };
    // Sharing dispatch alone does not make a call-dominated wrapper profitable.
    // Preserve the existing deferral unless MIR already eliminated a callee.
    if m.inline_epoch.is_none() && !super::body_is_jit_profitable(ops, &m.constants) {
        return plan_mir_leaf(m);
    }
    let leaders: Vec<_> = m.blocks.iter().map(|b| b.bytecode_pc).collect();
    let mut sites = super::find_spec_sites(ops, &m.constants, &leaders, ob, true);
    sites.retain(|pc, site| {
        calls.contains(pc) && !matches!(site.kind, SpecCalleeKind::ArithIntrinsic { .. })
    });
    // Filtering out inlined calls, named sites and arithmetic leaves holes in
    // the baseline's slot numbering. Assign dense indices before taking addresses.
    for (slot, site) in sites.values_mut().enumerate() {
        site.slot = slot;
    }
    let epoch = ob.function_epoch();
    let mut slots: Vec<Option<super::SpecSlot>> = (0..sites.len()).map(|_| None).collect();
    for site in sites.values() {
        slots[site.slot] = Some(super::SpecSlot::for_site(
            site.kind,
            epoch,
            site.sym,
            site.expected_bits,
        ));
    }
    let slots: Box<[super::SpecSlot]> = slots
        .into_iter()
        .map(|slot| slot.expect("spec slots are numbered densely"))
        .collect();
    plan_mir_leaf_with_spec(m, sites, slots)
}

fn plan_mir_leaf_with_spec(
    m: &mir::MirFunction,
    spec_sites: HashMap<usize, super::SpecSite>,
    spec_slots: Box<[super::SpecSlot]>,
) -> MirLeafPlan {
    use mir::{MirOp, PredKind as MP};
    let insts = || m.blocks.iter().flat_map(|b| b.insts.iter());
    let has_opaque = insts().any(|i| matches!(i.op, MirOp::Opaque { .. }));
    let has_generic_call = insts().any(|i| match &i.op {
        MirOp::Opaque {
            op: Op::Call(_), ..
        } => !spec_sites.contains_key(&i.pc),
        MirOp::Opaque {
            op: Op::Apply(_), ..
        } => true,
        MirOp::Opaque {
            op: op @ Op::CallBuiltinSym(..),
            ..
        } => super::named_builtin_call(op).is_none(),
        _ => false,
    });
    let has_named_builtin = insts().any(|i| {
        matches!(
            &i.op, MirOp::Opaque { op, .. } if super::named_builtin_call(op).is_some()
        )
    });
    // `NEOVM_JIT_LEAF_EFFECTS`: a leaf call (no GC, Lisp or deopt in its
    // whole lowering) qualifies too. The plan is the JIT's (AOT never reads
    // this admission bit).
    let leaf_effects = super::jit_leaf_effects_on();
    let has_unqualified_adapter = insts().any(|i| {
        matches!(
            &i.op, MirOp::Opaque { op, .. } if !spec_sites.contains_key(&i.pc) && !super::named_builtin_call(op)
                .is_some_and(|call| call.fast_effects.is_read_only())
                && !(leaf_effects && super::calls::opcode_site_is_leaf_call(op, false))
        )
    });
    // Any op that goes through a runtime shim: an `Opaque`, an `Eq` (the
    // symbols-with-position slow path), a `symbolp`/`integerp`/`numberp`.
    let has_adapter_site = insts().any(|i| {
        matches!(
            i.op,
            MirOp::Opaque { .. }
                | MirOp::Eq(..)
                | MirOp::Pred(MP::Symbolp | MP::Integerp | MP::Numberp, _)
        )
    });
    let has_backedge = m.blocks.iter().any(|b| {
        mir::successor_edges(&b.term)
            .any(|(t, _)| m.blocks[t.0 as usize].bytecode_pc <= b.bytecode_pc)
    });
    let precise = has_opaque || has_backedge;
    let cons_repl = mir::cons_scalar_repl_targets(m);
    let has_escaping_cons = insts()
        .any(|i| matches!(i.op, MirOp::Cons(..)) && cons_repl[i.result.0 as usize].is_none());
    let max_call_args = insts()
        .filter_map(|i| match &i.op {
            MirOp::Opaque { op, .. } => super::simple_effect(op).ok().map(|(needs, _)| needs),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let max_depth = insts()
        .map(|i| i.pre_stack.len())
        .chain(m.blocks.iter().map(|b| b.params.len()))
        .chain(
            m.blocks
                .iter()
                .flat_map(|b| mir::successor_edges(&b.term).map(|(_, args)| args.len())),
        )
        .max()
        .unwrap_or(0);
    let rooting_sites = insts()
        .filter(|i| matches!(&i.op, MirOp::Opaque { op, .. } if super::is_rooting_site_op(op)))
        .count();
    let stack_guard = insts().any(|i| {
        matches!(&i.op, MirOp::Opaque { op, .. } if super::stack_guard::op_may_reenter_lisp(op))
    });
    MirLeafPlan {
        #[cfg(test)]
        has_opaque,
        has_generic_call,
        has_unqualified_adapter,
        has_named_builtin,
        spec_sites,
        spec_slots,
        has_backedge,
        precise,
        needs_rt: has_adapter_site || has_escaping_cons || has_backedge,
        cons_repl,
        max_call_args,
        max_depth,
        rooting_sites,
        stack_guard,
    }
}

/// **MIR Tier-2 lowering.** Lower a [`mir::MirFunction`] to a [`CompiledLeaf`] by
/// driving CLIF emission from the MIR instead of a bytecode walk. Wired into
/// `compile_bytecode_function_inner` as the live optimizing tier. A *pure* body
/// (arithmetic / comparisons / type predicates / car-cdr / stack — no shim-using
/// ops) needs no vmctx and reruns the interpreter from the start on a failing
/// guard (sound: no side effect precedes any guard). A looping or call-bearing
/// body threads vmctx + runtime shims and uses precise deopt: a back-edge poll
/// can collect and run Lisp hooks, so restarting across it is not sound.
///
/// Uses CLIF **block parameters** as the SSA phis — each MIR block becomes a
/// CLIF block whose params are its entry operand stack, and terminator edges
/// pass the live stack as block arguments. Validated by differential tests
/// against the interpreter and the force-deopt gate.
#[cfg(test)]
pub(crate) fn lower_mir_pure(m: &mir::MirFunction) -> Result<CompiledLeaf, CompileError> {
    lower_mir_with_plan(m, plan_mir_leaf(m))
}

pub(super) fn lower_mir_with_plan(
    m: &mir::MirFunction,
    plan: MirLeafPlan,
) -> Result<CompiledLeaf, CompileError> {
    use mir::MirOp;

    // Loops and shim-lowered ops route EVERY guard to STATUS_DEOPT_AT, so a
    // deopt never replays work across a call or a poll's Lisp hooks. Virtual
    // conses are reconstructed on cold exits, preserving frame aliases. They
    // cannot cross a safepoint or outgoing edge. Cons allocation itself never
    // collects, so reconstruction needs no intermediate GC root publication.

    // --- JIT-only module prologue (the wrapper). ----------------------------
    // The three ObjectModule-incompatible seams that stay here (and out of the
    // generic build fn `build_mir_leaf_fn`): `builder.symbol(...)` bakes the shim
    // host addresses (AOT replaces this with `Linkage::Import` + dlopen);
    // `JITModule::new` (AOT: `ObjectModule::new`); `finalize_definitions` +
    // `get_finalized_function` below (AOT: `ObjectModule::finish()` + `dlsym`).

    // Precise-deopt spill buffer + cells, sized to the deepest pre-op operand stack
    // (the framestate a post-call guard spills). Empty/inert for pure bodies (which
    // keep the rerun-from-start STATUS_DEOPT path).
    let deopt_spill: Box<[core::cell::Cell<i64>]> = if plan.precise {
        (0..plan.max_depth)
            .map(|_| core::cell::Cell::new(0))
            .collect()
    } else {
        Box::from([])
    };
    let deopt_meta: Box<DeoptCells> = Box::new(DeoptCells::new());

    // R1a: per-leaf heap-constant reloc vector — collect the DISTINCT heap-object
    // constants (deduped by tagged bits) so generated code loads each from
    // reloc_data[idx] instead of baking its heap pointer as an immediate (untraced
    // by the GC, unportable to an AOT .so). Fixnums + non-heap immediates (nil/t)
    // stay baked. Allocated here (before the FunctionBuilder) so reloc_data.as_ptr()
    // is stable when the loads bake its base address (same pattern as deopt_spill).
    let mut reloc_vals: Vec<Value> = Vec::new();
    let mut reloc_index: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
    for blk in &m.blocks {
        for inst in &blk.insts {
            match &inst.op {
                MirOp::Const(v) => {
                    let bits = v.bits();
                    if (bits & FIXNUM_CHECK_MASK) != FIXNUM_CHECK_VALUE
                        && super::value_needs_jit_gc_root(*v)
                        && !reloc_index.contains_key(&bits)
                    {
                        reloc_index.insert(bits, reloc_vals.len() as u32);
                        reloc_vals.push(*v);
                    }
                }
                MirOp::Opaque { op, .. } => {
                    super::collect_op_non_canonical_sym_reloc(
                        op,
                        &m.constants,
                        &mut reloc_vals,
                        &mut reloc_index,
                    );
                    if let Op::Call(n) = *op
                        && let Some(site) = plan.spec_sites.get(&inst.pc)
                        && site.kind == super::SpecCalleeKind::Bytecode
                        // SAFETY: `site.expected_bits` was captured from the live obarray binding.
                        && unsafe {
                            pure_inline::PureBytecodeInlinePlan::try_build(
                                site.expected_bits,
                                n as usize,
                            )
                        }
                        .is_some()
                    {
                        let v = unsafe {
                            /* SAFETY: JIT constant-pool word */
                            Value::from_bits(site.expected_bits as usize)
                        };
                        if !reloc_index.contains_key(&v.bits()) {
                            reloc_index.insert(v.bits(), reloc_vals.len() as u32);
                            reloc_vals.push(v);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let reloc_data: Box<[Value]> = reloc_vals.into_boxed_slice();

    // The entry's declared name (see `lower_leaf_full_osr`).
    let label =
        super::super::stats::perf_map::active_label(super::super::stats::perf_map::LabelTier::Mir);
    let entry_name = label.as_deref().unwrap_or("__neovm_mir_leaf");
    #[cfg(test)]
    super::super::stats::perf_map::record_entry_name_for_test(entry_name);
    // Before the build: with entry counting on, the prologue bakes the
    // address of `obs.entries`, and a profiling leaf's code the address of
    // its countdown (`tier2`).
    let mut obs = LeafObs::new(super::super::stats::entry_counting_enabled());
    obs.t2 = super::super::tier2::cells_for_build();

    // Build + define the leaf via the module-generic seam (`build_mir_leaf_fn`)
    // into the thread's persistent module (or a module of its own; see
    // `shared::define_jit_leaf`), then finalize it. The buffers are owned here
    // and threaded in by reference so their addresses (baked into the
    // generated loads) stay stable and so the wrapper can move them into the
    // returned `CompiledLeaf`. A runtime-free body's own module registers no
    // shim symbols (it calls none).
    // A MIR body is frameless and never patched (see the leaf below).
    let abi = super::LeafAbi::for_build(
        /*aot=*/ false,
        /*osr=*/ false,
        m.arity,
        /*frameless=*/ true,
        /*dynamic_prefix=*/ 0,
        super::direct_call::has_exact_mir_self_site(m, &plan.spec_sites),
    );
    let defined =
        super::shared::define_jit_leaf(plan.needs_rt || obs.emit().t2.is_some(), |sink| {
            build_mir_leaf_fn(
                sink,
                m,
                &deopt_spill,
                &deopt_meta,
                &reloc_data,
                &reloc_index,
                &plan,
                entry_name,
                Linkage::Local,
                /*aot=*/ false,
                obs.emit(),
                abi,
            )
        })?;

    let entry = defined.entry;
    if entry.is_null() {
        // A deferred backend (`jit::bg`): see `lower_leaf_full_osr`.
        super::super::bg::note_spec_bindings(
            plan.spec_sites
                .values()
                .filter(|s| !s.kind.is_cbsym())
                .map(|s| {
                    (
                        s.slot,
                        // SAFETY: round-trip of interned ids stored in JIT lowering descriptors (peer seal N8).
                        unsafe { neovm_value::intern::SymId::from_raw(s.sym) },
                        s.expected_bits,
                    )
                }),
        );
    }
    super::super::stats::asm_dump::flush(&super::super::stats::asm_dump::AsmLeafInfo {
        tier: super::super::stats::perf_map::LabelTier::Mir,
        entry_name,
        entry,
        regalloc: active_regalloc_choice().name(),
        clif_insts: super::clif_size_now().0,
    });
    obs.label = label.map(String::into_boxed_str);
    let spec_slot_kinds = super::spec_slot_kinds_of(&plan.spec_sites, plan.spec_slots.len());

    Ok(CompiledLeaf {
        tier: LeafTier::Mir,
        regalloc: active_regalloc_choice(),
        profit_gate_bypassed: super::profit_gate_bypassed_now(),
        call_heavy: super::call_heavy_now(),
        clif_insts: super::clif_size_now().0,
        clif_blocks: super::clif_size_now().1,
        arity: m.arity,
        frame_bytes: 0,
        required: m.arity,
        has_rest: false,
        pure_nargs_mask: super::leaf::PureNargsMask::EMPTY,
        has_binds: false,
        has_handlers: false,
        needs_vmctx: super::heap_inline::inline_heap_sites() > 0,
        // Set by compile_bytecode_function_inner after a successful inline pass.
        inline_epoch: None,
        // A shim-bearing body runs a side effect ahead of its (precise) deopts, so
        // it must never rerun-from-start (the refuse-to-rerun guard).
        has_side_effects: plan.precise,
        // Baseline default; compile_bytecode_function_inner overrides with the
        // actual inlined-callee SymIds after the inline pass.
        inline_deps: Box::from([]),
        spec_slots: plan.spec_slots,
        spec_expected: Box::from([]),
        deopt_spill,
        deopt_meta,
        chains: Box::from([]),
        reloc_data,
        // JIT bakes its bases as iconst; the 4th entry arg is ignored.
        sidecar: None,
        // MIR leaves are only built for unpatched sources (see
        // compile_bytecode_function_inner).
        dynamic_prefix: 0,
        obs,
        compiled_level: crate::emacs_core::jit::ReoptLevel::Speculative,
        retired: core::cell::Cell::new(false),
        tier1_fallback: std::cell::RefCell::new(None),
        spec_slot_kinds,
        feedback_holds: Box::from([]),
        abi,
        entry_shape: super::EntryShape::of(abi, false, false, false),
        register_thunk: super::reg_abi::register_thunk_for(abi),
        entry,
        _backing: defined.backing,
    })
}

/// The host ISA for the compile in progress (its allocator is
/// [`active_regalloc_choice`]): built once per allocator per process and
/// shared ([`build_jit_isa`] has the flags). Building it probes the host CPU
/// through `cranelift_native` and resolves every setting by name, work that
/// used to run on every compile; the cache keys on everything the flags
/// depend on (the allocator; the checker and verifier switches are process
/// constants). `NEOVM_JIT_ISA_CACHE=off` rebuilds per compile (the
/// single-build A/B arm).
pub(crate) fn jit_isa() -> Result<cranelift_codegen::isa::OwnedTargetIsa, CompileError> {
    jit_isa_for(active_regalloc_choice())
}

/// [`jit_isa`] for an explicit allocator: a backend that compiles another
/// thread's function (`jit::bg`) has no compile scope of its own.
pub(crate) fn jit_isa_for(
    choice: RegallocChoice,
) -> Result<cranelift_codegen::isa::OwnedTargetIsa, CompileError> {
    if !isa_cache_enabled() {
        return build_jit_isa(choice);
    }
    static ISAS: [std::sync::OnceLock<cranelift_codegen::isa::OwnedTargetIsa>;
        RegallocChoice::COUNT] = [std::sync::OnceLock::new(), std::sync::OnceLock::new()];
    let slot = &ISAS[choice.index()];
    if let Some(isa) = slot.get() {
        return Ok(isa.clone());
    }
    // Built outside the lock: a failure is returned, not cached, and a
    // racing builder's identical ISA is simply dropped.
    let built = build_jit_isa(choice)?;
    Ok(slot.get_or_init(|| built).clone())
}

/// `NEOVM_JIT_ISA_CACHE=off`: build the ISA afresh for every compile (the
/// pre-cache behaviour). Read once.
pub(crate) fn isa_cache_enabled() -> bool {
    #[cfg(test)]
    if let Some(on) = ISA_CACHE_TEST_OVERRIDE.with(std::cell::Cell::get) {
        return on;
    }
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("NEOVM_JIT_ISA_CACHE").as_deref() != Ok("off"))
}

#[cfg(test)]
thread_local! {
    static ISA_CACHE_TEST_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Force the ISA cache on or off for this thread (tests only).
#[cfg(test)]
pub(crate) fn force_isa_cache_for_test(on: bool) {
    ISA_CACHE_TEST_OVERRIDE.with(|c| c.set(Some(on)));
}

/// Build the host ISA for `choice`, with cranelift-jit's own flag defaults
/// (`use_colocated_libcalls=false`, `is_pic=false` — mirrored by the AOT
/// module builder, which flips only `is_pic`) plus ONE deliberate change:
/// the Cranelift IR **verifier** runs only in debug builds. Cranelift enables
/// it by default and `JITBuilder::new` inherited that, so every production
/// tier-up paid a full IR verification pass (~12% of the compile Ir on the
/// fontify sim's 352-op font-lock body). The verifier exists to catch
/// lowering bugs, which debug/test builds still do; release compiles are
/// trusted the same way a shipped compiler's are.
pub(crate) fn build_jit_isa(
    choice: RegallocChoice,
) -> Result<cranelift_codegen::isa::OwnedTargetIsa, CompileError> {
    use cranelift_codegen::settings::{self, Configurable};
    let init_err = |e: String| CompileError::Backend(BackendError::ModuleInit(e));
    let mut flags = settings::builder();
    if super::code_placement::needs_machine_cfg() {
        flags
            .set("machine_code_cfg_info", "true")
            .map_err(|e| init_err(e.to_string()))?;
    }
    flags
        .set("use_colocated_libcalls", "false")
        .map_err(|e| init_err(e.to_string()))?;
    flags
        .set("is_pic", "false")
        .map_err(|e| init_err(e.to_string()))?;
    flags
        .set("regalloc_algorithm", choice.cranelift_setting())
        .map_err(|e| init_err(e.to_string()))?;
    if regalloc_checker_enabled() {
        flags
            .set("regalloc_checker", "true")
            .map_err(|e| init_err(e.to_string()))?;
    }
    flags
        .set(
            "enable_verifier",
            if cfg!(debug_assertions) {
                "true"
            } else {
                "false"
            },
        )
        .map_err(|e| init_err(e.to_string()))?;
    cranelift_native::builder()
        .map_err(|e| init_err(e.to_string()))?
        .finish(settings::Flags::new(flags))
        .map_err(|e| init_err(e.to_string()))
}

/// Which regalloc2 allocator a Cranelift compile runs.
///
/// Measured on the same binary (2026-09-05, `tmp/rr/wf2/ab-regalloc.sh`):
/// `Fast` halves compile time (mean 399 → 209 µs, max 1.46 → 0.43 ms per
/// leaf — a keystroke-time stall) and cuts a compile-bound fixture by 11%,
/// but its code runs ~10% more instructions on the call-heavy benchmark. So
/// it is a per-compile choice (`choose_regalloc`), never a global one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegallocChoice {
    /// regalloc2's single-pass allocator (`fastalloc`): compiles fast.
    Fast,
    /// regalloc2's backtracking allocator (`ion`, Cranelift's default): the
    /// better code.
    Full,
}

impl RegallocChoice {
    /// How many allocators there are (per-allocator tables).
    #[doc(hidden)]
    pub const COUNT: usize = 2;

    /// This allocator's slot in a per-allocator table.
    #[doc(hidden)]
    pub fn index(self) -> usize {
        match self {
            RegallocChoice::Fast => 0,
            RegallocChoice::Full => 1,
        }
    }

    /// The value of Cranelift's `regalloc_algorithm` setting.
    #[doc(hidden)]
    pub fn cranelift_setting(self) -> &'static str {
        match self {
            RegallocChoice::Fast => "single_pass",
            RegallocChoice::Full => "backtracking",
        }
    }

    /// The short name the JIT reports print (`fast`/`full`).
    #[doc(hidden)]
    pub fn name(self) -> &'static str {
        match self {
            RegallocChoice::Fast => "fast",
            RegallocChoice::Full => "full",
        }
    }
}

/// Why a compile is happening, which decides its allocator (see
/// [`choose_regalloc`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegallocPolicy {
    /// An entry tier-up: the body's shape decides.
    Auto,
    /// The full allocator regardless of shape: an OSR entry (a loop that is
    /// already running), or a re-tier of a leaf that proved hot.
    Full,
}

thread_local! {
    /// The allocator of the compile in progress on this thread. `Full`
    /// outside any [`RegallocScope`], so every path that does not opt in
    /// compiles exactly as before.
    static ACTIVE_REGALLOC: std::cell::Cell<RegallocChoice> =
        const { std::cell::Cell::new(RegallocChoice::Full) };
}

/// The allocator of the compile in progress (see [`ACTIVE_REGALLOC`]).
pub(crate) fn active_regalloc_choice() -> RegallocChoice {
    ACTIVE_REGALLOC.with(|c| c.get())
}

/// RAII scope: every ISA built inside it uses `choice`; the previous choice
/// is restored on drop (a nested compile restores its parent's).
#[must_use = "the thread-local extent ends when this guard drops"]
#[derive(Debug)]
pub(crate) struct RegallocScope {
    _scope: neovm_value::tls_scope::TlsScope<RegallocChoice, std::cell::Cell<RegallocChoice>>,
}

static_assertions::assert_not_impl_any!(RegallocScope: Send, Sync);

impl RegallocScope {
    #[doc(hidden)]
    pub fn enter(choice: RegallocChoice) -> Self {
        Self {
            _scope: neovm_value::tls_scope::TlsScope::new(&ACTIVE_REGALLOC, choice),
        }
    }
}

/// `NEOVM_JIT_REGALLOC`: `single_pass` (`fast`) or `backtracking` (`full`)
/// forces one allocator for every JIT compile — the A/B knob. Unset (or any
/// other value) means the policy in [`choose_regalloc`].
pub(crate) fn forced_regalloc() -> Option<RegallocChoice> {
    use std::sync::OnceLock;
    static FORCED: OnceLock<Option<RegallocChoice>> = OnceLock::new();
    *FORCED
        .get_or_init(|| parse_regalloc_choice(std::env::var("NEOVM_JIT_REGALLOC").ok().as_deref()))
}

/// The accepted spellings of `NEOVM_JIT_REGALLOC`; anything else = policy.
pub(crate) fn parse_regalloc_choice(value: Option<&str>) -> Option<RegallocChoice> {
    match value.map(str::trim) {
        Some("single_pass" | "single-pass" | "fastalloc" | "fast") => Some(RegallocChoice::Fast),
        Some("backtracking" | "ion" | "full") => Some(RegallocChoice::Full),
        _ => None,
    }
}

/// The allocator policy: a forced choice wins, then a nonzero bytecode-op cap
/// selects full allocation for every body at or below it. Larger bodies retain
/// the original policy: full for a `Full` request or unbounded work -- a back
/// edge, or a self-recursive call (see `regalloc_for_shape`) -- so its code
/// quality is worth the compile, and the fast one for
/// a straight-line or branchy body (bounded work per entry — and it re-tiers
/// to `Full` if the interpreter keeps entering it; see `retier_heat`).
pub(crate) fn choose_regalloc(
    forced: Option<RegallocChoice>,
    policy: RegallocPolicy,
    has_back_edge: bool,
    call_heavy: bool,
    op_count: usize,
    small_max: usize,
) -> RegallocChoice {
    if let Some(forced) = forced {
        return forced;
    }
    // The ISA is selected before lowering, so this is source bytecode size,
    // never the CLIF size (and covers baseline, MIR and OSR compiles alike).
    if small_max != 0 && op_count <= small_max {
        return RegallocChoice::Full;
    }
    // Above the cap, retain the fast allocator for call-heavy bodies: the
    // full allocator would spend ~90% of a ~38M-instruction compile
    // (regalloc2 ion, org editing probe 2026-09-05) improving code that is
    // not where the time goes. Fast even when it loops, and never re-tiered.
    if call_heavy {
        return RegallocChoice::Fast;
    }
    if policy == RegallocPolicy::Full || has_back_edge {
        RegallocChoice::Full
    } else {
        RegallocChoice::Fast
    }
}

/// `NEOVM_JIT_REGALLOC_CHECKER=1`: run regalloc2's checker after every
/// allocation (a verification harness for the allocator choice; slow).
fn regalloc_checker_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("NEOVM_JIT_REGALLOC_CHECKER").as_deref() == Ok("1"))
}

/// Whether a constant `Value` must be routed through the per-leaf reloc vector
/// when lowering for **AOT** (`true`) instead of being baked as an `iconst`.
///
/// A baked immediate is only valid in the SESSION that emitted it. Two kinds of
/// constant carry session-specific bits and so cannot be baked into a
/// cross-session `.so`:
///   * HEAP OBJECTS (string/cons/vector/float) — the bits are a heap pointer
///     (already routed through reloc by R1a, via `is_heap_object()`).
///   * SYMBOLS other than `nil`/`t` — the bits encode a `SymId`, which is
///     INTERN-ORDER dependent (`intern.rs`: `SymId(symbols.len())`), so the same
///     name interns to a different id in a different session. `nil`/`t` are
///     pre-seeded at fixed ids 0/1, so they ARE session-stable and stay baked.
///
/// Everything else — fixnums (chars are fixnums in `[0, MAX_CHAR]`), `nil`, `t`
/// — is a universal immediate with session-stable bits and is baked in both
/// tiers. For the JIT (`aot=false`) only heap objects reloc (symbols bake, which
/// is correct same-session and keeps the JIT byte-identical); the broader symbol
/// reloc applies ONLY to AOT. (Audit #16.)
pub(crate) fn const_relocs_for_aot(v: Value) -> bool {
    v.is_heap_object() || (v.is_bare_symbol() && v != Value::NIL && v != Value::T)
}

/// Module-generic build seam for [`lower_mir_with_plan`]: sets up the leaf ABI
/// signature, lowers the MIR through a `FunctionBuilder`, then hands the
/// function to `sink` ([`super::LeafSink::define_leaf`]), returning its
/// `FuncId`. CLIF output is
/// byte-identical to the previous in-line lowering — this is a pure extraction.
///
/// Generic over `M: Module` so the same lowering drives the `JITModule` JIT
/// path today and an `ObjectModule` AOT path later, unchanged. The buffers
/// (`deopt_spill`/`deopt_meta`/`reloc_data`) are borrowed: their stable
/// addresses are baked into the generated code, and the caller retains
/// ownership to move them into the `CompiledLeaf`.
///
/// This fn deliberately contains NONE of the three ObjectModule-incompatible
/// JIT seams, which stay in the [`lower_mir_with_plan`] wrapper:
///   * `builder.symbol(...)`    — AOT: `Linkage::Import` resolved via dlopen.
///   * `finalize_definitions()` — AOT: `ObjectModule::finish()`.
///   * `get_finalized_function` — AOT: `dlsym` of the exported entry symbol.
///
/// `pub(crate)` so the AOT path (`jit::aot`) can drive it with `M = ObjectModule`.
///
/// `entry_name` / `entry_linkage` parameterize ONLY the entry's symbol-table
/// declaration (not the CLIF body, which stays byte-identical): the JIT wrapper
/// passes `("__neovm_mir_leaf", Linkage::Local)` exactly as before, while the AOT
/// path passes a unique `("__neovm_aot_{hash}_{tag}", Linkage::Export)` so the
/// `.o` exports a symbol the loader can `dlsym`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_mir_leaf_fn<S: LeafSink>(
    sink: &mut S,
    m: &mir::MirFunction,
    deopt_spill: &[core::cell::Cell<i64>],
    deopt_meta: &DeoptCells,
    reloc_data: &[Value],
    reloc_index: &std::collections::HashMap<usize, u32>,
    plan: &MirLeafPlan,
    entry_name: &str,
    entry_linkage: Linkage,
    // R1c-sidecar: false → JIT (bases baked as `iconst` from the passed-in buffer
    // addresses, unchanged/fast); true → AOT (bases loaded from the 4th entry arg,
    // the per-thread `LeafSidecar`, since the addresses are session-specific). The
    // CLIF body is otherwise identical — same RESULTS either way.
    aot: bool,
    // JIT only: the entry and poll counters and a profiling leaf's
    // countdown; see `build_leaf_fn`.
    emit: super::LeafEmit<'_>,
    // The entry's shape (`reg_abi`): memory for AOT, register for an
    // eligible JIT body when the knob is on.
    abi: super::LeafAbi,
) -> Result<cranelift_module::FuncId, CompileError> {
    let rootwin_census = RootWinCounterScope::enter();
    debug_assert!(
        abi == super::LeafAbi::Memory || !aot,
        "AOT entries keep the memory ABI"
    );
    imm_pool_reset();
    guards_emitted_reset();
    rootwin_carry_reset();
    super::cold_exits::begin_function();
    use mir::{BinKind, CmpKind, MirOp, MirTerm, PredKind as MP, UnaryKind as MU};

    // The block-parameter type fixpoint (the MIR twin of the baseline's
    // `compute_known_fixnum_slots`): `types[v]` is what `v` provably is at
    // run time. A `Fixnum`-typed value skips its tag guard in `mir_as_raw`
    // and its GC root at a call — so this ONE table must feed both.
    let types = mir::infer_value_types(m);
    let n_fixnum_params = m
        .blocks
        .iter()
        .flat_map(|b| b.params.iter())
        .filter(|p| types[p.0 as usize] == mir::LispType::Fixnum)
        .count();

    // Phase-0 fix: this reset + the post-finalize set below used to exist only
    // in the baseline `build_leaf_fn`, so a Tier-2 compile's trace line
    // reported the PREVIOUS baseline compile's IR stats.
    LAST_IR_STATS.with(|c| c.set((0, 0, 0, 0)));

    let frontend_config = sink.module().target_config();
    let call_conv = frontend_config.default_call_conv;
    let ptr_ty = frontend_config.pointer_type();

    // Unified 4-param entry ABI: fn(vmctx, args, out, sidecar) -> status. The
    // `sidecar` param is the per-(thread,leaf) base block (LeafSidecar). AOT code
    // reads its bases from it (`aot=true`); JIT code declares it but never reads
    // it (`aot=false`, bases stay `iconst`), so the dispatch passes null.
    // The register ABI (`reg_abi`) takes the arguments as parameters instead
    // and returns (value, status).
    let sig = abi.signature(call_conv, ptr_ty);

    let mut func = Function::with_name_signature(UserFuncName::user(0, 0), sig.clone());
    let mut fbctx = sink.take_builder_context();
    {
        let mut fb = FunctionBuilder::new(&mut func, &mut fbctx);

        // One CLIF block per MIR block, params = the MIR block's params.
        let clif_blocks: Vec<Block> = m
            .blocks
            .iter()
            .map(|blk| {
                let cb = fb.create_block();
                for _ in &blk.params {
                    fb.append_block_param(cb, types::I64);
                }
                cb
            })
            .collect();

        // Runtime context for polls, calls and allocation. The sink's module
        // declares the shim set; each shim is imported on first use.
        let mut rt = if plan.needs_rt {
            // Qualified ordinary calls and named builtins share the baseline
            // emitter. AOT plans have no ordinary call slots yet.
            let shapes = jit_direct_shapes();
            let groups = super::ShimGroups {
                throw_flow:
                    crate::emacs_core::jit::compile::shim_refs::ThrowShimSelection::Unavailable,
                subr_spec: plan.spec_sites.values().any(|s| s.kind.is_round1_subr()),
                cbsym_spec: plan.has_named_builtin,
                tier2_profile: emit.t2.is_some(),
                direct_shapes: !aot && (shapes.optional || shapes.rest),
                call_census: !aot && jit_call_census_on(),
                direct_framed: !aot && shapes.framed,
                collection_journal: jit_gen0_collection_journal_on(),
                collection_observation_gate: !aot
                    && super::shim_refs::collection_observation_gate_enabled(),
                hof: false,
            };
            let refs = super::RtRefs::new(
                sink.shim_ids(call_conv, ptr_ty, groups)?,
                groups,
                fb.func,
                call_conv,
                ptr_ty,
            );
            let vmctx_var = fb.declare_var(ptr_ty);
            let call_args_slot = fb.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (plan.max_call_args.max(1) * 8) as u32,
                3,
            ));
            let call_result_slot =
                fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
            Some(RtCtx {
                refs,
                vmctx_var,
                ptr_ty,
                forward_atomics: super::atomic_forward::ForwardAtomics::for_isa(
                    sink.module().isa(),
                ),
                call_args_slot,
                call_result_slot,
                rootwin: None,
                heap: None,
                inline_alloc: !aot && super::jit_inline_alloc_on(),
                direct_sites: std::cell::Cell::new(0),
                self_direct_source: super::direct_call::source_for_abi(abi),
                poll: emit.poll(),
                inline_entry_cache: None,
                release_epoch: m.inline_epoch,
            })
        } else {
            None
        };
        let t2_refs = if emit.t2.is_some() && rt.is_none() {
            Some(super::t2_profile::pure_entry_refs(
                sink, fb.func, call_conv, ptr_ty,
            )?)
        } else {
            None
        };
        let backedge_counter = plan.has_backedge.then(|| {
            fb.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3))
        });
        // The deopt-buffer base addresses (for the JIT `iconst` path). The CLIF
        // `DeoptRefs` (iconst or sidecar-load) is materialized in the entry block
        // below, once it is populated and the sidecar param is available.
        let (spill_base_addr, meta_pc_addr, meta_depth_addr, meta_handlers_addr) =
            baked_deopt_addrs(
                deopt_spill.as_ptr() as i64,
                &deopt_meta.pc as *const core::cell::Cell<i64> as i64,
                &deopt_meta.depth as *const core::cell::Cell<i64> as i64,
                &deopt_meta.handlers as *const core::cell::Cell<i64> as i64,
            );
        // ALL-PRECISE deopt for shim-bearing bodies (see mir_deopt_block): never
        // rerun-from-start after a side effect. Pure bodies keep the shared
        // rerun block.
        let precise = plan.precise;
        debug_assert!(
            !precise || deopt_spill.len() >= plan.max_depth,
            "the precise-deopt spill buffer holds the deepest framestate"
        );
        let cons_repl = &plan.cons_repl;
        let mut pending: Vec<PendingDeopt> = Vec::new();
        // Shared signal-propagation block (returns STATUS_SIGNAL), created lazily by
        // the first call lowering.
        let mut signal_exit: Option<Block> = None;

        // Map every MIR value to its CLIF value (filled in dominance order: a
        // single forward pass works because the MIR is SSA and block params
        // carry all cross-block values).
        let mut cval: Vec<Option<ClifValue>> = vec![None; m.value_types.len()];
        // Per-value form: true if `cval` holds an UNTAGGED raw fixnum (unboxing).
        // Fixnum arithmetic results + fixnum constants stay raw WITHIN a block (no
        // intermediate retag/untag/re-guard); boundaries (returns, predicates,
        // car/cdr, cross-block args) retag. Block params/args + non-fixnum values
        // are tagged (false) — no raw phis (the simpler, sound scope). A param
        // the fixpoint proved `Fixnum` skips its tag guard, and the untagged
        // form of any tagged value is memoized per block in `raw_twin`, never
        // written back (see `mir_as_raw`).
        let mut cval_raw: Vec<bool> = vec![false; m.value_types.len()];
        let mut proven_fixnum: Vec<bool> =
            types.iter().map(|t| *t == mir::LispType::Fixnum).collect();
        let mut raw_twin: Vec<Option<ClifValue>> = vec![None; m.value_types.len()];
        // Every `MirValue` is defined and used within ONE block (edge args are
        // the source block's values; the target sees only its own params), which
        // is what lets `raw_twin` skip a per-block reset and lets `proven_fixnum`
        // stand in for the baseline's per-block-entry set. Checked in debug.
        let owner: Vec<u32> = {
            let mut o = vec![u32::MAX; m.value_types.len()];
            for (bi, blk) in m.blocks.iter().enumerate() {
                for p in &blk.params {
                    o[p.0 as usize] = bi as u32;
                }
                for inst in &blk.insts {
                    o[inst.result.0 as usize] = bi as u32;
                }
            }
            o
        };

        // Shared deopt landing block: pure bodies rerun the interpreter from the
        // start (STATUS_DEOPT), created lazily on the first guard.
        let mut deopt: Option<Block> = None;

        // Function-entry block: stash the out pointer + load args, jump into MIR
        // block 0 passing the args as block params.
        let entry = fb.create_block();
        fb.append_block_params_for_function_params(entry);
        fb.switch_to_block(entry);
        if let Some(counter) = emit.entry_counter {
            debug_assert!(!aot, "AOT code never counts entries");
            emit_entry_count(&mut fb, ptr_ty, counter);
        }
        let entry_params = fb.block_params(entry).to_vec();
        if let Some(t2) = emit.t2 {
            debug_assert!(!aot, "only a JIT entry leaf profiles");
            let refs = rt
                .as_ref()
                .map(|rt| &rt.refs)
                .or(t2_refs.as_ref())
                .expect("profiling refs");
            super::t2_profile::emit_entry_countdown(&mut fb, ptr_ty, refs, t2);
        }
        // A body that can re-enter Lisp guards the native stack at entry
        // (`stack_guard`); the rest of the entry code then runs in the block
        // after the guard, on its parameters.
        let entry_params = match rt.as_ref() {
            Some(rt) if plan.stack_guard => {
                super::stack_guard::emit_entry_stack_guard(&mut fb, rt, abi, &entry_params)
            }
            _ => entry_params,
        };
        // Memory: `[vmctx, args, out, sidecar]`. Register: `[vmctx, aux,
        // a0..]` (`aux` in the sidecar word's place; no `args`, no `out`).
        let (vmctx_param, args_ptr, out_ptr, fourth_param) = match abi {
            super::LeafAbi::Memory => (
                entry_params[0],
                Some(entry_params[1]),
                Some(entry_params[2]),
                entry_params[3],
            ),
            super::LeafAbi::Register { .. } => (entry_params[0], None, None, entry_params[1]),
        };
        // The arguments first: nothing below writes the caller's argument
        // slot, and read here the pointer to it dies at once, instead of
        // staying live across the root-window prologue's cold grow call
        // (a callee-saved copy and a restore on every entry).
        // `NEOVM_JIT_ARGS_FIRST=off` reads them last, as before.
        let load_args = |fb: &mut FunctionBuilder| -> Vec<BlockArg> {
            (0..m.arity)
                .map(|i| {
                    let v = match args_ptr {
                        Some(args_ptr) => fb.ins().load(
                            types::I64,
                            MemFlagsData::trusted(),
                            args_ptr,
                            (i * 8) as i32,
                        ),
                        // Register ABI: the arguments are the parameters.
                        None => entry_params[2 + i],
                    };
                    BlockArg::Value(v)
                })
                .collect()
        };
        let args_first = jit_args_first_on().then(|| load_args(&mut fb));
        if let Some(slot) = backedge_counter {
            let one = fb.ins().iconst(types::I64, 1);
            fb.ins().stack_store(ptr_ty, one, slot, 0);
        }
        if let Some(rt) = rt.as_mut() {
            fb.def_var(rt.vmctx_var, vmctx_param);
            // Root-window base + capacity check once per activation instead
            // of once per site (`HoistedRootWin`), on the baseline's rule:
            // only a body with rooting sites (those dereference the vmctx
            // anyway, so it is a real Context — a site-free body may be
            // entered with a null one), and only when a site can run more
            // than once per activation (two sites, or one in a loop). The
            // un-hoisted per-site sequence was the whole MIR-vs-baseline
            // gap on shim-heavy bodies: a 47-op dhrystone body lowered to
            // 593 CLIF instructions here against the baseline's 382.
            let sites = plan.rooting_sites;
            if plan.max_depth > 0 && (sites >= 2 || (sites == 1 && plan.has_backedge)) {
                emit_hoisted_root_window_prologue(&mut fb, rt, vmctx_param, plan.max_depth);
            }
        }
        // R1c-sidecar: the 4th entry param (the per-thread `*const LeafSidecar`).
        // Read only in AOT mode; JIT ignores it. The entry block dominates every
        // block, so a base materialized here is valid in any (incl. cold) block.
        let sidecar_param = aot.then_some(fourth_param);
        // R1a: base address of the heap-constant reloc vector, materialized once
        // near entry. JIT bakes the Box address as `iconst`; AOT loads it from the
        // sidecar (session-specific). `None` when the body references no heap
        // constants (then nothing loads off it).
        let reloc_base = if reloc_data.is_empty() {
            None
        } else if aot {
            let sc = sidecar_param.expect("AOT sets sidecar_param");
            Some(fb.ins().load(
                ptr_ty,
                MemFlagsData::trusted(),
                sc,
                LeafSidecar::OFF_RELOC_BASE,
            ))
        } else {
            Some(
                fb.ins()
                    .iconst(ptr_ty, baked_reloc_addr(reloc_data.as_ptr() as i64)),
            )
        };
        // The deopt-buffer bases (iconst or sidecar-load), materialized in the
        // entry block so they dominate the cold precise-deopt blocks.
        let deopt_refs = materialize_deopt_refs(
            &mut fb,
            ptr_ty,
            aot,
            /*has_precise_deopt=*/ precise,
            sidecar_param,
            spill_base_addr,
            meta_pc_addr,
            meta_depth_addr,
            meta_handlers_addr,
        );
        let arg_vals = args_first.unwrap_or_else(|| load_args(&mut fb));
        fb.ins().jump(clif_blocks[0], &arg_vals);

        for (bi, blk) in m.blocks.iter().enumerate() {
            let cb = clif_blocks[bi];
            fb.switch_to_block(cb);
            // A block head can be reached from more than one predecessor, so
            // the record of which root-window slots already hold their value
            // (`RootWinCarry`) is dropped here, as at a bytecode leader.
            rootwin_carry_reset();
            // Bind this block's params to the CLIF block params.
            let bp = fb.block_params(cb).to_vec();
            for (p, &cv) in blk.params.iter().zip(bp.iter()) {
                cval[p.0 as usize] = Some(cv);
            }

            for inst in &blk.insts {
                let r = inst.result.0 as usize;
                debug_assert!(
                    mir::op_operands(&inst.op).all(|v| owner[v.0 as usize] == bi as u32),
                    "MIR operands are block-local (block {bi}, {:?})",
                    inst.op
                );
                match &inst.op {
                    MirOp::Arg(_) => {
                        // The param already holds the argument (bound above).
                    }
                    MirOp::InlineEntry => {
                        // An inlined FUNCTION entry: the original boundary
                        // ran arbitrary Lisp, so a green leaf revalidates
                        // here (see InlineSiteReentry::MayReenter).
                        if precise && let Some(epoch) = m.inline_epoch {
                            if aot {
                                return Err(CompileError::UnsupportedOp("aot-inline-epoch"));
                            }
                            let d = mir_deopt_block(
                                &mut fb,
                                precise,
                                inst,
                                &cval,
                                &cval_raw,
                                cons_repl,
                                rt.as_ref(),
                                &mut deopt,
                                &mut pending,
                            )?;
                            if let Some(guard) =
                                (InlineSiteReentry::MayReenter { epoch }).entry_guard()
                            {
                                emit_mir_inline_entry_guard(
                                    &mut fb,
                                    rt.as_ref().expect("precise inline runtime"),
                                    guard,
                                    d,
                                )?;
                            }
                        }
                    }
                    MirOp::Const(v) => {
                        // Which non-fixnum consts route through the reloc vector vs
                        // bake: JIT relocs heap objects only (symbols bake — valid
                        // same-session, keeps the JIT byte-identical); AOT also
                        // relocs non-nil/t symbols, whose baked SymId would be
                        // session-specific in a cross-session `.so` (audit #16).
                        let needs_reloc = if aot {
                            const_relocs_for_aot(*v)
                        } else {
                            v.is_heap_object()
                        };
                        if (v.bits() & FIXNUM_CHECK_MASK) == FIXNUM_CHECK_VALUE {
                            // Fixnum constant (incl chars) -> keep raw (untagged integer).
                            cval[r] = Some(
                                fb.ins()
                                    .iconst(types::I64, (v.bits() as i64) >> FIXNUM_SHIFT),
                            );
                            cval_raw[r] = true;
                        } else if !needs_reloc {
                            // Session-stable immediate (nil/t/char/...): no
                            // session-specific bits, so bake the tagged bits directly.
                            cval[r] = Some(fb.ins().iconst(types::I64, v.bits() as i64));
                        } else {
                            // Session-specific const (heap object always; under AOT
                            // also a non-nil/t symbol): load from the per-leaf reloc
                            // vector (R1a) — never bake session-specific bits, so the
                            // code is GC-pointer-free AND cross-session AOT-portable.
                            let idx = reloc_index[&v.bits()];
                            let base = reloc_base.expect("reloc_base set when reloc nonempty");
                            cval[r] = Some(fb.ins().load(
                                types::I64,
                                MemFlagsData::trusted(),
                                base,
                                (idx * 8) as i32,
                            ));
                        }
                    }
                    MirOp::Bin(kind, a, b) => {
                        let d = mir_deopt_block(
                            &mut fb,
                            precise,
                            inst,
                            &cval,
                            &cval_raw,
                            cons_repl,
                            rt.as_ref(),
                            &mut deopt,
                            &mut pending,
                        )?;
                        let av = mir_as_raw(
                            &mut fb,
                            &cval,
                            &cval_raw,
                            &mut raw_twin,
                            &proven_fixnum,
                            *a,
                            d,
                        )?;
                        let bv = mir_as_raw(
                            &mut fb,
                            &cval,
                            &cval_raw,
                            &mut raw_twin,
                            &proven_fixnum,
                            *b,
                            d,
                        )?;
                        let res = match kind {
                            BinKind::Add => raw_fixnum_addsub(&mut fb, d, false, av, bv),
                            BinKind::Sub => raw_fixnum_addsub(&mut fb, d, true, av, bv),
                            BinKind::Mul => raw_fixnum_mul(&mut fb, d, av, bv),
                            BinKind::Div => raw_fixnum_divrem(&mut fb, d, false, av, bv),
                            BinKind::Rem => raw_fixnum_divrem(&mut fb, d, true, av, bv),
                            BinKind::Max => raw_fixnum_maxmin(&mut fb, false, av, bv),
                            BinKind::Min => raw_fixnum_maxmin(&mut fb, true, av, bv),
                        };
                        cval[r] = Some(res);
                        cval_raw[r] = true;
                    }
                    MirOp::Unary(kind, a) => {
                        let k = match kind {
                            MU::Add1 => UnaryKind::Add1,
                            MU::Sub1 => UnaryKind::Sub1,
                            MU::Negate => UnaryKind::Negate,
                        };
                        let d = mir_deopt_block(
                            &mut fb,
                            precise,
                            inst,
                            &cval,
                            &cval_raw,
                            cons_repl,
                            rt.as_ref(),
                            &mut deopt,
                            &mut pending,
                        )?;
                        let av = mir_as_raw(
                            &mut fb,
                            &cval,
                            &cval_raw,
                            &mut raw_twin,
                            &proven_fixnum,
                            *a,
                            d,
                        )?;
                        cval[r] = Some(raw_fixnum_unop(&mut fb, d, k, av));
                        cval_raw[r] = true;
                    }
                    MirOp::Cmp(kind, a, b) => {
                        let cc = match kind {
                            CmpKind::NumEq => IntCC::Equal,
                            CmpKind::Lt => IntCC::SignedLessThan,
                            CmpKind::Gt => IntCC::SignedGreaterThan,
                            CmpKind::Le => IntCC::SignedLessThanOrEqual,
                            CmpKind::Ge => IntCC::SignedGreaterThanOrEqual,
                        };
                        let d = mir_deopt_block(
                            &mut fb,
                            precise,
                            inst,
                            &cval,
                            &cval_raw,
                            cons_repl,
                            rt.as_ref(),
                            &mut deopt,
                            &mut pending,
                        )?;
                        let av = mir_as_raw(
                            &mut fb,
                            &cval,
                            &cval_raw,
                            &mut raw_twin,
                            &proven_fixnum,
                            *a,
                            d,
                        )?;
                        let bv = mir_as_raw(
                            &mut fb,
                            &cval,
                            &cval_raw,
                            &mut raw_twin,
                            &proven_fixnum,
                            *b,
                            d,
                        )?;
                        let cond = fb.ins().icmp(cc, av, bv);
                        let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
                        let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                        cval[r] = Some(fb.ins().select(cond, t, nil));
                    }
                    MirOp::Pred(kind, a) => {
                        let k = match kind {
                            MP::Null | MP::Not => PredKind::Null,
                            MP::Consp => PredKind::Consp,
                            MP::Stringp => PredKind::Stringp,
                            MP::Listp => PredKind::Listp,
                            // The symbols-with-position / bignum slow paths
                            // are shims: the baseline's arm, via the adapter.
                            MP::Symbolp | MP::Integerp | MP::Numberp => {
                                let bop = match kind {
                                    MP::Symbolp => Op::Symbolp,
                                    MP::Integerp => Op::Integerp,
                                    _ => Op::Numberp,
                                };
                                let rt = rt
                                    .as_ref()
                                    .ok_or(CompileError::UnsupportedOp("mir-adapter-no-rt"))?;
                                lower_mir_inst_via_baseline(
                                    &mut fb,
                                    inst,
                                    &bop,
                                    m,
                                    &mut cval,
                                    &mut cval_raw,
                                    cons_repl,
                                    rt,
                                    &mut pending,
                                    &mut signal_exit,
                                    reloc_base,
                                    reloc_index,
                                    aot,
                                    plan.max_call_args,
                                    None,
                                    false,
                                )?;
                                continue;
                            }
                        };
                        let a = mir_as_tagged(&mut fb, &cval, &cval_raw, *a)?;
                        cval[r] = Some(lower_predicate(&mut fb, k, a));
                    }
                    MirOp::CarCdr { cdr, safe, arg } => {
                        // If `arg` is a scalar-replaced (eliminated) cons, forward the
                        // read directly to its car/cdr operand SSA value — no consp
                        // guard, no allocation, no lower_car_cdr. Carry cval_raw so a
                        // raw fixnum stays raw across the elided cons. (Checked BEFORE
                        // mir_deopt_block — a forwarded read never deopts.)
                        if let Some((car_v, cdr_v)) = cons_repl[arg.0 as usize] {
                            let src = if *cdr { cdr_v } else { car_v };
                            cval[r] = cval[src.0 as usize];
                            cval_raw[r] = cval_raw[src.0 as usize];
                            // The read IS the operand, so its proof and its
                            // untagged twin carry over too (the builder types
                            // a CarCdr `Any`; the fixpoint does not see
                            // through an elided cons). The rooting skip still
                            // reads `types[r]` — `Any` — so it stays rooted.
                            proven_fixnum[r] = proven_fixnum[src.0 as usize];
                            raw_twin[r] = raw_twin[src.0 as usize];
                        } else {
                            let d = if *safe {
                                None
                            } else {
                                Some(mir_deopt_block(
                                    &mut fb,
                                    precise,
                                    inst,
                                    &cval,
                                    &cval_raw,
                                    cons_repl,
                                    rt.as_ref(),
                                    &mut deopt,
                                    &mut pending,
                                )?)
                            };
                            let a = mir_as_tagged(&mut fb, &cval, &cval_raw, *arg)?;
                            cval[r] = Some(lower_car_cdr(&mut fb, d, *cdr, *safe, a));
                        }
                    }
                    // A CALL: a GC safepoint + a side effect. Force-tag every value
                    // that survives it (a raw fixnum cannot cross the safepoint —
                    // the GC would trace the untagged i64 as a pointer), root the
                    // live-across-call residual, dispatch the generic shim for an
                    // unclassified or AOT call, propagate a signal, and on STATUS_OK
                    // push the tagged result. The body's guards are all precise
                    // (`precise == has_call`), so no rerun-from-start re-runs this.
                    MirOp::Opaque { op, args }
                        if matches!(op, Op::Call(_) | Op::Apply(_))
                            && !plan.spec_sites.contains_key(&inst.pc) =>
                    {
                        let rt = rt
                            .as_ref()
                            .ok_or(CompileError::UnsupportedOp("mir-call-no-rt"))?;
                        let n = match op {
                            Op::Call(n) | Op::Apply(n) => *n as usize,
                            _ => unreachable!("guarded to Call/Apply"),
                        };
                        let is_apply = matches!(op, Op::Apply(_));
                        if args.len() != n + 1 {
                            return Err(CompileError::UnsupportedOp("mir-call-arity"));
                        }
                        // Marshal the n args (args[1..]) tagged into the call buffer.
                        for (i, a) in args[1..].iter().enumerate() {
                            let v = mir_force_tagged(&mut fb, &mut cval, &mut cval_raw, *a)?;
                            fb.ins()
                                .stack_store(rt.ptr_ty, v, rt.call_args_slot, (i * 8) as i32);
                        }
                        let func_val =
                            mir_force_tagged(&mut fb, &mut cval, &mut cval_raw, args[0])?;
                        // Residual = operand-stack values live ACROSS the call (the
                        // pre-op stack below func+args). Root them (force-tagged) so a
                        // GC inside the callee can trace them.
                        let residual_len = inst.pre_stack.len().saturating_sub(n + 1);
                        // Gather the to-root residuals (force-tag ALL so
                        // downstream `cval` state never moves; skip provably-
                        // immediate MIR types when the opt is on).
                        let on = jit_lever1_on();
                        let mut to_root: Vec<ClifValue> = Vec::with_capacity(residual_len);
                        for k in 0..residual_len {
                            let rv = inst.pre_stack[k];
                            let v = mir_force_tagged(&mut fb, &mut cval, &mut cval_raw, rv)?;
                            // The SAME inferred table the guard elision reads:
                            // a wrong `Fixnum` here is a missing root (a UAF),
                            // not a deopt, so debug builds trap on a skipped
                            // residual whose tag is not the fixnum tag.
                            let ty = types[rv.0 as usize];
                            if on && ty.never_needs_gc_root() {
                                if cfg!(debug_assertions) && ty == mir::LispType::Fixnum {
                                    let tag = band_imm_p(&mut fb, v, FIXNUM_CHECK_MASK as i64);
                                    let not_fix = fb.ins().icmp_imm_u(
                                        IntCC::NotEqual,
                                        tag,
                                        FIXNUM_CHECK_VALUE as i64,
                                    );
                                    fb.ins().trapnz(
                                        not_fix,
                                        cranelift_codegen::ir::TrapCode::unwrap_user(4),
                                    );
                                }
                                continue;
                            }
                            to_root.push(v);
                        }
                        // CONDITIONAL ROOTING: residuals here are typed
                        // Unknown/Any but empirically resolve to immediates
                        // (fixnum accumulators, symbols) on the hot paths, so
                        // test the tags INLINE and branch around all three
                        // rooting shims (save + push_many + restore) when
                        // nothing is heap. `!(is_fixnum | is_symbol)` is the
                        // exact layout-anchored `is_heap_object` (see the
                        // lever-1 correctness note); the shim's own re-test
                        // keeps any over-approximation harmless.
                        let saved = if to_root.is_empty() {
                            // Live residuals, all skipped by type: the callee
                            // runs with `top` at the base and may overwrite
                            // every slot (`RootWinCarry` rule 1). This arm
                            // skips by MIR TYPE while the adapter's arms skip
                            // only literal immediates, so a value skipped here
                            // can be one an adapter site stored and recorded.
                            rootwin_carry_reset();
                            CondRoots::NONE
                        } else {
                            CondRoots {
                                base: Some(emit_root_window_stores(&mut fb, rt, &to_root)),
                            }
                        };
                        let vmctx = fb.use_var(rt.vmctx_var);
                        let args_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_args_slot, 0);
                        let out_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0);
                        let n_val = fb.ins().iconst(types::I64, n as i64);
                        let shim = rt
                            .refs
                            .get(fb.func, if is_apply { Shim::Apply } else { Shim::Call });
                        let call = fb
                            .ins()
                            .call(shim, &[vmctx, func_val, args_addr, n_val, out_addr]);
                        let status = fb.inst_results(call)[0];
                        emit_cond_residual_roots_post(&mut fb, rt, saved);
                        // STATUS_OK -> continue; anything else is STATUS_SIGNAL.
                        let se = *signal_exit.get_or_insert_with(|| fb.create_block());
                        let cont = fb.create_block();
                        let ok = icmp_imm_p(&mut fb, IntCC::Equal, status, STATUS_OK);
                        fb.ins().brif(ok, cont, &[], se, &[]);
                        fb.switch_to_block(cont);
                        fb.seal_block(cont);
                        let result =
                            fb.ins()
                                .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
                        cval[r] = Some(result);
                        cval_raw[r] = false;
                    }
                    // A non-escaping cons (escape analysis) is ELIDED: emit nothing,
                    // leave cval[r]=None — every use is a CarCdr that forwards to the
                    // operands.
                    MirOp::Cons(..) if cons_repl[r].is_some() => {}
                    // An escaping cons uses the non-collecting neovm_jit_cons shim.
                    // A pure body may rerun from the start: a fresh unshared object
                    // is not observable yet. A precise body spills the real Value
                    // normally. Tag both fields before storing them in the heap;
                    // no root publication is needed across this allocation.
                    MirOp::Cons(car, cdr) => {
                        let rt = rt
                            .as_ref()
                            .ok_or(CompileError::UnsupportedOp("mir-cons-no-rt"))?;
                        let car_v = mir_force_tagged(&mut fb, &mut cval, &mut cval_raw, *car)?;
                        let cdr_v = mir_force_tagged(&mut fb, &mut cval, &mut cval_raw, *cdr)?;
                        // No residual rooting: the cons shim is pure
                        // allocation and never reaches a GC safe point (see
                        // `neovm_jit_cons`), so nothing live across it can be
                        // collected. Infallible — no STATUS branch / signal
                        // exit. Inline, it bumps the cons region through the
                        // vmctx (`heap_inline`); the shim is the refill.
                        let result = if rt.inline_alloc {
                            super::heap_inline::emit_inline_cons(&mut fb, rt, car_v, cdr_v)
                        } else {
                            let cons = rt.refs.get(fb.func, Shim::Cons);
                            let call = fb.ins().call(cons, &[car_v, cdr_v]);
                            fb.inst_results(call)[0]
                        };
                        cval[r] = Some(result);
                        cval_raw[r] = false;
                    }
                    // Every other shim-using op — `eq` (the symbols-with-
                    // position slow path), a variable op, a builtin, a list
                    // op — is the baseline's arm, through the adapter.
                    MirOp::Eq(..) | MirOp::Opaque { .. } => {
                        let bop = match &inst.op {
                            MirOp::Opaque { op, .. } => op,
                            _ => &Op::Eq,
                        };
                        let rt = rt
                            .as_ref()
                            .ok_or(CompileError::UnsupportedOp("mir-adapter-no-rt"))?;
                        lower_mir_inst_via_baseline(
                            &mut fb,
                            inst,
                            bop,
                            m,
                            &mut cval,
                            &mut cval_raw,
                            cons_repl,
                            rt,
                            &mut pending,
                            &mut signal_exit,
                            reloc_base,
                            reloc_index,
                            aot,
                            plan.max_call_args,
                            plan.spec_sites.get(&inst.pc).map(|site| {
                                (
                                    site.sym,
                                    site.expected_bits,
                                    baked_spec_slot_addr(
                                        &plan.spec_slots[site.slot] as *const super::SpecSlot
                                            as i64,
                                        site.slot,
                                        std::mem::size_of::<super::SpecSlot>(),
                                    ),
                                    site.slot,
                                    site.kind,
                                )
                            }),
                            blk.insts
                                .last()
                                .is_some_and(|last| std::ptr::eq(last, inst))
                                && matches!(blk.term, MirTerm::Return(v) if v == inst.result),
                        )?;
                    }
                }
            }

            // Terminator.
            debug_assert!(
                mir::term_operands(&blk.term).all(|v| owner[v.0 as usize] == bi as u32),
                "MIR terminator operands are block-local (block {bi})"
            );
            match &blk.term {
                MirTerm::Return(v) => {
                    let rv = mir_as_tagged(&mut fb, &cval, &cval_raw, *v)?;
                    super::reg_abi::emit_leaf_return(&mut fb, abi, out_ptr, Some(rv), STATUS_OK);
                }
                MirTerm::Goto { target, args } => {
                    // Cross-block args are tagged (block params are tagged).
                    // Force-tag (write-back) rather than plain retag: the
                    // block ends here, and a value repeated in the arg list
                    // then retags ONCE instead of per mention.
                    let mut values = Vec::with_capacity(args.len());
                    for v in args {
                        values.push(mir_force_tagged(&mut fb, &mut cval, &mut cval_raw, *v)?);
                    }
                    let a: Vec<BlockArg> = values.iter().copied().map(BlockArg::Value).collect();
                    if m.blocks[target.0 as usize].bytecode_pc <= blk.bytecode_pc {
                        emit_backedge_jump_with_args(
                            &mut fb,
                            rt.as_ref().expect("backedge implies rt"),
                            backedge_counter.expect("backedge implies counter"),
                            &mut signal_exit,
                            &values,
                            None,
                            clif_blocks[target.0 as usize],
                            &a,
                            &[],
                            &mut Vec::new(),
                            // The poll's release-point revalidation resumes at
                            // the loop head (MIR bodies carry no physical
                            // inline frames; handlers are always empty).
                            Some(super::BackedgeExtras {
                                pc: m.blocks[target.0 as usize].bytecode_pc as usize,
                                frames: None,
                                deopts: &mut pending,
                            }),
                        );
                    } else {
                        fb.ins().jump(clif_blocks[target.0 as usize], &a);
                    }
                }
                MirTerm::Branch {
                    cond,
                    on_nil,
                    taken,
                    taken_args,
                    fallthrough,
                    fallthrough_args,
                    ..
                } => {
                    // Force-tag (write-back): both edges' arg sequences are
                    // emitted straight-line before the brif, so a raw value
                    // present on BOTH edges (the common shape — a loop
                    // accumulator) used to be retagged TWICE per boundary
                    // (mir_as_tagged has no memo). The attack pass measured
                    // ~2 duplicate shl+or pairs per branch chunk on the
                    // big-body bench. The block ends at the terminator, so
                    // clearing the raw mask costs nothing.
                    let c = mir_force_tagged(&mut fb, &mut cval, &mut cval_raw, *cond)?;
                    let is_nil = fb
                        .ins()
                        .icmp_imm_u(IntCC::Equal, c, Value::NIL.bits() as i64);
                    let mut ta: Vec<BlockArg> = Vec::with_capacity(taken_args.len());
                    for v in taken_args {
                        ta.push(BlockArg::Value(mir_force_tagged(
                            &mut fb,
                            &mut cval,
                            &mut cval_raw,
                            *v,
                        )?));
                    }
                    let mut fa: Vec<BlockArg> = Vec::with_capacity(fallthrough_args.len());
                    for v in fallthrough_args {
                        fa.push(BlockArg::Value(mir_force_tagged(
                            &mut fb,
                            &mut cval,
                            &mut cval_raw,
                            *v,
                        )?));
                    }
                    // Only a taken backward edge counts toward the poll. A
                    // trampoline carries exactly that edge's tagged stack,
                    // including ElsePop's retained condition when applicable.
                    // The loop-head pc rides along for the poll's release
                    // revalidation.
                    let mut trampolines = Vec::new();
                    let mut edge_target = |target: mir::MirBlockId| {
                        let dest = &m.blocks[target.0 as usize];
                        let cb = clif_blocks[target.0 as usize];
                        if dest.bytecode_pc > blk.bytecode_pc {
                            return cb;
                        }
                        let tramp = fb.create_block();
                        for _ in &dest.params {
                            fb.append_block_param(tramp, types::I64);
                        }
                        trampolines.push((tramp, cb, dest.bytecode_pc as usize));
                        tramp
                    };
                    let tb = edge_target(*taken);
                    let fbk = edge_target(*fallthrough);
                    // brif takes the `then` block when the condition is true.
                    if *on_nil {
                        fb.ins().brif(is_nil, tb, &ta, fbk, &fa);
                    } else {
                        fb.ins().brif(is_nil, fbk, &fa, tb, &ta);
                    }
                    for (tramp, target, dest_pc) in trampolines {
                        fb.switch_to_block(tramp);
                        fb.seal_block(tramp);
                        let values = fb.block_params(tramp).to_vec();
                        let args: Vec<BlockArg> =
                            values.iter().copied().map(BlockArg::Value).collect();
                        emit_backedge_jump_with_args(
                            &mut fb,
                            rt.as_ref().expect("backedge implies rt"),
                            backedge_counter.expect("backedge implies counter"),
                            &mut signal_exit,
                            &values,
                            None,
                            target,
                            &args,
                            &[],
                            &mut Vec::new(),
                            // Same loop-head release revalidation as the Goto
                            // edge above; this trampoline's own target pc.
                            Some(super::BackedgeExtras {
                                pc: dest_pc,
                                frames: None,
                                deopts: &mut pending,
                            }),
                        );
                    }
                }
            }
        }

        if let Some(db) = deopt {
            fb.switch_to_block(db);
            super::cold_exits::mark_exit_cold(&mut fb, db, super::cold_exits::ColdExit::Rerun);
            super::reg_abi::emit_leaf_return(&mut fb, abi, None, None, STATUS_DEOPT);
        }

        // Per-site precise-deopt blocks (call-bearing bodies): spill the captured
        // framestate (retagging raw slots in the cold block) + return STATUS_DEOPT_AT.
        // No-op for pure bodies (pending is empty).
        // The MIR tier has no float sites (`gate:float-site`), so no flonums.
        emit_pending_deopts(&mut fb, deopt_refs, &mut pending, None, abi);

        // Signal propagation from a call: return STATUS_SIGNAL (the Flow is stashed
        // in the Context by the shim). No binds/handlers to unwind — build_mir bails
        // on those, so a MIR leaf never registers any.
        if let Some(se) = signal_exit {
            fb.switch_to_block(se);
            fb.seal_block(se);
            super::cold_exits::mark_exit_cold(&mut fb, se, super::cold_exits::ColdExit::Signal);
            super::reg_abi::emit_leaf_return(&mut fb, abi, None, None, STATUS_SIGNAL);
        }

        fb.seal_all_blocks();
        fb.finalize(frontend_config);
    }
    sink.return_builder_context(fbctx);
    LAST_IR_STATS.with(|c| {
        let (_, _, sites, slots) = c.get();
        c.set((
            func.dfg.num_insts() as u32,
            func.layout.blocks().count() as u32,
            sites,
            slots,
        ));
    });
    let rootwin_counts = rootwin_census.snapshot();
    let rw_stores = rootwin_counts.emitted();
    let rw_elided = rootwin_counts.elided();
    dump_clif(
        &func,
        &format!(
            "mir blocks={} fixnum_params={n_fixnum_params} guards={} untags={} retags={} rw_stores={rw_stores} rw_elided={rw_elided} entry={entry_name}",
            m.blocks.len(),
            guards_emitted(),
            untags_emitted(),
            retags_emitted()
        ),
    );

    super::note_clif_size(&func);
    let id = sink.define_leaf(
        super::LeafEntry {
            name: entry_name,
            linkage: entry_linkage,
            signature: &sig,
        },
        func,
        super::super::stats::asm_dump::want_disasm(aot),
    )?;
    rootwin_census.finish();
    Ok(id)
}

/// Per-function runtime-call machinery: shim references plus the vmctx variable
/// and the scratch stack slots `Call` spills through. Present only when the body
/// re-enters the runtime (`Cons` / `Call`).
pub(crate) struct RtCtx {
    pub(crate) refs: RtRefs,
    /// The `*mut Context` function parameter, carried in an SSA variable so any
    /// block can read it.
    pub(crate) vmctx_var: Variable,
    /// Pointer type of the target (for `stack_addr`).
    pub(crate) ptr_ty: Type,
    /// Compiler-only target policy for publishing atomic descriptor slots.
    pub(crate) forward_atomics: super::ForwardAtomics,
    /// Spill buffer for outgoing call arguments (max `Call` nargs in the body).
    pub(crate) call_args_slot: StackSlot,
    /// 8-byte result slot the call shim writes through.
    pub(crate) call_result_slot: StackSlot,
    /// Root-window state hoisted to the function entry (baseline leaves;
    /// `None` keeps the per-site sequence): see [`HoistedRootWin`].
    pub(crate) rootwin: Option<HoistedRootWin>,
    /// The running context's `*const TaggedHeap`, loaded once in the entry
    /// block for a body whose inline heap sites justify it
    /// (`heap_inline::hoist_heap_ptr`); `None` makes each site load it.
    pub(crate) heap: Option<ClifValue>,
    /// Compiler-only branch order from decoded explicit Cons store sites.
    /// This carries no Lisp identity and is not published into native state.
    /// Allocate conses and box floats inline (`heap_inline`): JIT code with
    /// `NEOVM_JIT_INLINE_ALLOC` on; never AOT, whose leaves keep the shims.
    pub(crate) inline_alloc: bool,
    /// Direct call sites emitted so far in this function
    /// (`direct_call::DIRECT_SITE_CAP` bounds them).
    pub(crate) direct_sites: std::cell::Cell<u32>,
    /// Parent source under the self-only policy, present only when this
    /// body selected the register ABI. Threading: immutable compiler-thread
    /// fact, with no Lisp values; no native address or runtime state is added.
    pub(crate) self_direct_source: Option<usize>,
    /// What the back-edge poll block writes besides the poll: the leaf's
    /// tick counter and its tier-spine loop credit (`t2_profile`).
    pub(crate) poll: super::t2_profile::PollEmit,
    /// Compile-local protocol flags; generated state belongs to this native
    /// activation and is invalidated on successful service polls.
    pub(crate) inline_entry_cache: Option<super::inline_entry_cache::EntryCache>,
    /// The obarray function epoch this leaf baked its inline facts at, iff
    /// the leaf baked a redefinable definition (`Some` exactly then:
    /// machine-op intrinsics, a fused named region, or MIR-inlined callee
    /// bodies). Its presence is the emission scope for the release-point
    /// revalidation: every MayReenter call return, every handler landing pad
    /// and the back-edge poll's slow-path return compare against it and
    /// deopt on a move; leaves that baked nothing redefinable — including
    /// HOF-only leaves, whose in-flight map activation is GNU-exact and
    /// whose callbacks are call-free by admission — emit nothing anywhere.
    /// `None` for AOT (no bake, no inline epoch).
    pub(crate) release_epoch: Option<u64>,
}

/// The residual root window's frame base, loaded once at entry, with its
/// capacity checked once for the largest window any site can need (the
/// body's max operand-stack depth). A site then emits one pointer load, its
/// stores and one `top` update instead of two loads, a compare, a branch, a
/// grow block and a pointer reload: on the org editing probe the per-site
/// sequence was ~40% of all CLIF instructions and ~36% of all blocks.
///
/// Sound because `top` is invariant between sites within one activation
/// (every site restores it; a nested activation works above it), so the
/// base loaded at entry is every site's base, and because capacity only
/// ever grows, so a nested activation's grow cannot invalidate the entry
/// check. The buffer POINTER can move on a nested grow, so a site reloads it.
#[derive(Clone, Copy)]
pub(crate) struct HoistedRootWin {
    /// The activation's frame base (`top` at entry).
    pub(crate) base: ClifValue,
    /// `base * 8`: the byte offset of slot 0 from the buffer pointer.
    pub(crate) byte_off: ClifValue,
}

thread_local! {
    /// Which root-window slots the hoisted sites of the function being
    /// lowered have already stored (see [`RootWinCarry`]). Reset per
    /// function and at every bytecode basic-block leader.
    static ROOTWIN_CARRY: RootWinCarry = const {
        RootWinCarry {
            stored: std::cell::RefCell::new(Vec::new()),
            counts: std::cell::Cell::new(RootWinCounts::ZERO),
            _thread: std::marker::PhantomData,
        }
    };
}

/// The per-window-index SSA value the last hoisted site stored.
///
/// The invariant: whenever control reaches a site, window slot `i` holds
/// `stored[i]` for every recorded `i`. Eliding a store whose recorded value
/// matches is then exact. Three rules keep it true:
///
/// 1. **Truncate at every site that can run a nested activation.** Between
///    two sites the slots below the first site's count are written by nobody
///    — our sites are the only writers of this frame's slots, a nested
///    activation works above `top`, and the collector only reads. Slots at or
///    above a site's count may be clobbered by the nested activation during
///    its call, so the record is truncated to that count — INCLUDING a count
///    of zero: a site that reaches its shim with live residuals but stores
///    none (every residual skipped as provably immediate) runs the callee
///    with `top` at the base, and the record must be emptied. A site whose
///    residual is EMPTY may skip this: every value it recorded is dead (all
///    live operand values are in a site's residual), so none can match again.
/// 2. **Merge at a conditional fallback.** An arm whose fast path stores
///    nothing (a GC-free read shim that cannot run a nested activation) and
///    whose fallback block roots for a general call has two store histories
///    meeting at its continuation. The record there is the MEET of the two
///    (`rootwin_carry_snapshot` / `rootwin_carry_meet`): an entry survives
///    only if both paths leave the same value in that slot.
/// 3. **Reset at a join.** Every other internal block an op's lowering
///    creates (status checks, guards) has all its predecessors inside that
///    op and runs the same stores on every path, so the only edges that can
///    reach a site with a different store history are jumps to a bytecode
///    leader (loop heads, branch targets, handlers, the OSR entry), a MIR
///    block head, a handler-dispatch block (emitted at the end of its
///    bytecode block but entered from one earlier site's signal edge), and a
///    back-edge poll block (a Switch compare chain emits one per backward
///    target, as sibling paths) — the record is dropped there.
///
/// Threading: compile-thread SSA history only, never Lisp/mutator state. The
/// vector retains its allocation across compilations. Separate scalar cells
/// let a diagnostic scope restore its enclosing census without borrowing the
/// vector, including during unwinding through a live vector borrow.
#[derive(Debug)]
struct RootWinCarry {
    stored: std::cell::RefCell<Vec<Option<ClifValue>>>,
    counts: std::cell::Cell<RootWinCounts>,
    _thread: std::marker::PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(RootWinCarry: Send, Sync);

#[cfg(test)]
thread_local! {
    static FORCE_SPEC_GUARD_MISS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Compile every cross-block spec site's callee check so it never matches
/// (tests only): exercises the generic call behind it.
#[cfg(test)]
pub(crate) fn force_spec_guard_miss_for_test(on: bool) {
    FORCE_SPEC_GUARD_MISS.with(|c| c.set(on));
}

/// Forget the carried record: a new function, a bytecode leader, a MIR block
/// head, or a site that runs a nested activation without storing anything.
pub(crate) fn rootwin_carry_reset() {
    ROOTWIN_CARRY.with(|c| c.stored.borrow_mut().clear());
}

/// The carried record as it stands — taken just before a conditional
/// fallback roots, i.e. the record on the path that skips the fallback.
pub(crate) fn rootwin_carry_snapshot() -> Vec<Option<ClifValue>> {
    ROOTWIN_CARRY.with(|c| c.stored.borrow().clone())
}

/// Merge a conditional fallback's store history with the path that skipped
/// it (`snapshot`): keep an entry only where both paths leave the same value
/// in the slot (rule 2 on [`RootWinCarry`]).
pub(crate) fn rootwin_carry_meet(snapshot: &[Option<ClifValue>]) {
    ROOTWIN_CARRY.with(|c| {
        let mut stored = c.stored.borrow_mut();
        let n = stored.len().min(snapshot.len());
        stored.truncate(n);
        for (slot, &other) in stored.iter_mut().zip(snapshot) {
            if *slot != other {
                *slot = None;
            }
        }
    });
}

/// Put back a record taken with [`rootwin_carry_snapshot`]: a block whose
/// only predecessor had that store history starts from it exactly.
pub(crate) fn rootwin_carry_restore(snapshot: &[Option<ClifValue>]) {
    ROOTWIN_CARRY.with(|c| {
        let mut stored = c.stored.borrow_mut();
        stored.clear();
        stored.extend_from_slice(snapshot);
    });
}

/// Test observer: `(stores emitted, elided)` for the last successfully defined
/// leaf. Production headers read their compilation scope's typed snapshot.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn rootwin_counters() -> (u32, u32) {
    rootwin_census::last_completed_counts().into()
}

thread_local! {
    /// Per-function pool of I64 immediates materialized once in the entry
    /// block (see [`imm_pool_define`]); empty for functions that do not opt
    /// in, so [`imm64`] falls back to a fresh `iconst`.
    static IMM_POOL: std::cell::RefCell<std::collections::HashMap<i64, ClifValue>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The immediates a baseline leaf pools at entry: the org editing probe's
/// CLIF census (2026-09-05) had 8,137 `iconst`s in 62 bodies, 842 distinct
/// values, and these few small ones were two thirds of them (1, 0, 3, 2, 4,
/// 7, 8, -8, ... — tag masks, slot strides, small counts).
pub(crate) const POOLED_IMMEDIATES: &[i64] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 24, 32, -1, -8,
];

/// Forget the pool (a new function).
pub(crate) fn imm_pool_reset() {
    IMM_POOL.with(|p| p.borrow_mut().clear());
}

/// Materialize `values` in the CURRENT block — which must be the entry
/// block, so every later use is dominated — and pool them.
///
/// Why this is safe for code quality: every pooled use below goes through an
/// ALU op whose x64 lowering folds an `iconst` operand into the instruction
/// (`cmp r, imm`, `and r, imm`, `add r, imm`, shifts by immediate), matched
/// on the operand's DEFINITION regardless of how many uses it has; a pooled
/// constant all of whose uses fold is never emitted and has no live range.
/// Constants that feed stores, calls or selects are deliberately NOT pooled
/// (Cranelift 0.134 does not rematerialize, so they would become long-lived
/// registers). The saving is IR the frontend and lowering never walk: one
/// definition per value per function instead of one per use.
pub(crate) fn imm_pool_define(fb: &mut FunctionBuilder, values: &[i64]) {
    IMM_POOL.with(|p| {
        let mut p = p.borrow_mut();
        for &k in values {
            let v = fb.ins().iconst(types::I64, k);
            p.insert(k, v);
        }
    });
}

/// An I64 immediate: the pooled entry-block value when `k` is pooled, else a
/// fresh `iconst`.
pub(crate) fn imm64(fb: &mut FunctionBuilder, k: i64) -> ClifValue {
    if let Some(v) = IMM_POOL.with(|p| p.borrow().get(&k).copied()) {
        return v;
    }
    fb.ins().iconst(types::I64, k)
}

fn is_i64(fb: &FunctionBuilder, x: ClifValue) -> bool {
    fb.func.dfg.value_type(x) == types::I64
}

/// `icmp_imm` through the pool for I64 operands (Cranelift's `icmp_imm_u`
/// materializes a fresh `iconst` per call).
pub(crate) fn icmp_imm_p(fb: &mut FunctionBuilder, cc: IntCC, x: ClifValue, k: i64) -> ClifValue {
    if is_i64(fb, x) {
        let c = imm64(fb, k);
        fb.ins().icmp(cc, x, c)
    } else {
        fb.ins().icmp_imm_u(cc, x, k)
    }
}

/// Whether the tagged value `v` carries the veclike tag
/// (`v & TAG_MASK == TAG_VECLIKE`), as a Cranelift truth value. A
/// symbol-with-pos is a veclike, so a value without this tag can never be
/// one — the `eq`/`symbolp` prefilter's premise.
pub(crate) fn has_veclike_tag(fb: &mut FunctionBuilder, v: ClifValue) -> ClifValue {
    let tag = band_imm_p(fb, v, TAG_MASK as i64);
    icmp_imm_p(
        fb,
        IntCC::Equal,
        tag,
        neovm_value::tagged::value::TAG_VECLIKE as i64,
    )
}

macro_rules! pooled_binop {
    ($name:ident, $op:ident, $imm:ident) => {
        /// Immediate-form ALU op through the pool for I64 operands.
        pub(crate) fn $name(fb: &mut FunctionBuilder, x: ClifValue, k: i64) -> ClifValue {
            if is_i64(fb, x) {
                let c = imm64(fb, k);
                fb.ins().$op(x, c)
            } else {
                fb.ins().$imm(x, k)
            }
        }
    };
}
pooled_binop!(iadd_imm_p, iadd, iadd_imm_u);
pooled_binop!(band_imm_p, band, band_imm_u);
pooled_binop!(bor_imm_p, bor, bor_imm_u);
pooled_binop!(sshr_imm_p, sshr, sshr_imm_u);
pooled_binop!(ushr_imm_p, ushr, ushr_imm_u);
pooled_binop!(ishl_imm_p, ishl, ishl_imm_u);

/// `*counter += 1` through a baked address (a load, an add and a store): the
/// instructions a leaf's entry block starts with when entry counting was on
/// at compile time
/// (`stats::entry_counting_enabled`). Never emitted otherwise, so default
/// code is unchanged. A Rust `Cell` in the leaf's `LeafObs`, not the Lisp
/// heap: no barrier, no safepoint, and it runs before any guard.
pub(crate) fn emit_entry_count(
    fb: &mut FunctionBuilder,
    ptr_ty: Type,
    counter: &core::cell::Cell<u64>,
) {
    let addr = fb
        .ins()
        .iconst(ptr_ty, baked_entry_counter_addr(counter.as_ptr() as i64));
    let n = fb.ins().load(types::I64, MemFlagsData::trusted(), addr, 0);
    let n1 = fb.ins().iadd_imm_s(n, 1);
    fb.ins().store(MemFlagsData::trusted(), n1, addr, 0);
}

#[cfg(test)]
mod deterministic_baked_addrs {
    use std::sync::atomic::{AtomicBool, Ordering};

    static PINNED: AtomicBool = AtomicBool::new(false);

    /// Fixed non-zero-halfword sentinel addresses (all 3 low 16-bit halfwords
    /// non-zero on aarch64 and within `is_runtime_address`) used ONLY in
    /// compile-only tests asserting post-regalloc machine-code identity across
    /// separate heap allocations.
    pub(super) const SPILL_BASE: i64 = 0x0076_38ce_d500;
    pub(super) const META_PC: i64 = 0x0076_38cd_aa30;
    pub(super) const META_DEPTH: i64 = 0x0076_38cd_aa38;
    pub(super) const META_HANDLERS: i64 = 0x0076_38cd_aa40;
    pub(super) const RELOC_BASE: i64 = 0x0076_38cf_b100;
    pub(super) const SPEC_SLOTS_BASE: i64 = 0x0076_38cf_c200;
    pub(super) const ENTRY_COUNTER: i64 = 0x0076_38cf_d300;

    /// RAII guard pinning JIT-baked heap-box addresses (`deopt_spill`,
    /// `deopt_meta`, `reloc_data`, `spec_slots`, entry counter) to fixed
    /// non-boundary sentinels across threads (including the background worker)
    /// so `aarch64` `load_constant` always emits identical `movz`/`movk` VCode
    /// lengths and `regalloc2` output is deterministic.
    ///
    /// SAFETY CONTRACT: callers MUST NOT execute any leaf compiled while this
    /// scope is active (the sentinel addresses are unmapped).
    pub(crate) struct DeterministicBakedAddrsScope {
        prev: bool,
    }

    impl DeterministicBakedAddrsScope {
        pub(crate) fn enter() -> Self {
            Self {
                prev: PINNED.swap(true, Ordering::AcqRel),
            }
        }
    }

    impl Drop for DeterministicBakedAddrsScope {
        fn drop(&mut self) {
            PINNED.store(self.prev, Ordering::Release);
        }
    }

    #[inline]
    pub(super) fn is_pinned() -> bool {
        PINNED.load(Ordering::Acquire)
    }
}

#[cfg(test)]
pub(crate) use deterministic_baked_addrs::DeterministicBakedAddrsScope;

#[inline(always)]
pub(crate) fn baked_deopt_addrs(
    spill: i64,
    pc: i64,
    depth: i64,
    handlers: i64,
) -> (i64, i64, i64, i64) {
    #[cfg(test)]
    if deterministic_baked_addrs::is_pinned() {
        return (
            deterministic_baked_addrs::SPILL_BASE,
            deterministic_baked_addrs::META_PC,
            deterministic_baked_addrs::META_DEPTH,
            deterministic_baked_addrs::META_HANDLERS,
        );
    }
    (spill, pc, depth, handlers)
}

#[inline(always)]
pub(crate) fn baked_reloc_addr(addr: i64) -> i64 {
    #[cfg(test)]
    if deterministic_baked_addrs::is_pinned() {
        return deterministic_baked_addrs::RELOC_BASE;
    }
    addr
}

#[inline(always)]
pub(crate) fn baked_spec_slot_addr(addr: i64, slot: usize, stride: usize) -> i64 {
    #[cfg(test)]
    if deterministic_baked_addrs::is_pinned() {
        return deterministic_baked_addrs::SPEC_SLOTS_BASE + (slot * stride) as i64;
    }
    let _ = (slot, stride);
    addr
}

#[inline(always)]
fn baked_entry_counter_addr(addr: i64) -> i64 {
    #[cfg(test)]
    if deterministic_baked_addrs::is_pinned() {
        return deterministic_baked_addrs::ENTRY_COUNTER;
    }
    addr
}

/// `NEOVM_JIT_DUMP_CLIF=<path>`: append every lowered function's CLIF (with
/// an `;; ops=N` header) to `path` — the IR-composition census.
///
/// Each record is formatted first and appended with ONE write, so processes
/// sharing the file (a parallel test run) interleave whole records, never
/// fragments of them: a before/after comparison can then sort the records.
pub(crate) fn dump_clif(func: &cranelift_codegen::ir::Function, header: &str) {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = CLIF_DUMP_TEST_OVERRIDE.with(|p| p.borrow().clone()) {
        if let Some(path) = forced {
            append_clif_record(&path, func, header);
        }
        return;
    }
    use std::sync::OnceLock;
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    let Some(path) = PATH.get_or_init(|| super::super::dump_knob_path("NEOVM_JIT_DUMP_CLIF"))
    else {
        return;
    };
    append_clif_record(path, func, header);
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static CLIF_DUMP_TEST_OVERRIDE: std::cell::RefCell<Option<Option<String>>> =
        const { std::cell::RefCell::new(None) };
}

/// Point the CLIF dump at `path` (or turn it off) for compiles on this
/// thread (tests only), without the process-global environment variable.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn force_clif_dump_for_test(path: Option<String>) {
    CLIF_DUMP_TEST_OVERRIDE.with(|p| *p.borrow_mut() = Some(path));
}

fn append_clif_record(path: &str, func: &cranelift_codegen::ir::Function, header: &str) {
    use std::io::Write;
    #[expect(
        clippy::disallowed_methods,
        reason = "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam."
    )]
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let record = format!(";; {header}\n{}\n\n", func.display());
        let _ = f.write_all(record.as_bytes());
    }
}

/// Emit the hoisted root-window prologue into the current (entry) block:
/// load the frame base, grow the buffer once if `max_slots` more slots may
/// not fit, and record the base for every site (`RtCtx::rootwin`).
pub(crate) fn emit_hoisted_root_window_prologue(
    fb: &mut FunctionBuilder,
    rt: &mut RtCtx,
    vmctx: ClifValue,
    max_slots: usize,
) {
    rootwin_carry_reset();
    let (_off_ptr, off_top, off_cap) = ctx_rootwin_offsets();
    let base = fb
        .ins()
        .load(types::I64, MemFlagsData::trusted(), vmctx, off_top);
    let need_max = iadd_imm_p(fb, base, max_slots as i64);
    let cap = fb
        .ins()
        .load(types::I64, MemFlagsData::trusted(), vmctx, off_cap);
    let fits = fb.ins().icmp(IntCC::UnsignedLessThanOrEqual, need_max, cap);
    let grow_blk = fb.create_block();
    let cont_blk = fb.create_block();
    fb.ins().brif(fits, cont_blk, &[], grow_blk, &[]);
    fb.switch_to_block(grow_blk);
    fb.seal_block(grow_blk);
    super::cold_exits::mark_exit_cold(fb, grow_blk, super::cold_exits::ColdExit::Grow);
    let rootwin_grow = rt.refs.get(fb.func, Shim::RootwinGrow);
    fb.ins().call(rootwin_grow, &[vmctx, need_max]);
    fb.ins().jump(cont_blk, &[]);
    fb.switch_to_block(cont_blk);
    fb.seal_block(cont_blk);
    let byte_off = ishl_imm_p(fb, base, 3);
    rt.rootwin = Some(HoistedRootWin { base, byte_off });
}

/// The baked words of an `Op::Call` site lowered as a direct call.
#[derive(Clone, Copy)]
struct DirectSiteWords {
    /// The byte-code object the symbol was bound to at compile time.
    expected: u64,
    /// The site's `SpecSlot` (its baked address).
    slot_ptr: i64,
    nargs: usize,
}

/// Lower an `Op::Call` site of a byte-code callee as a direct call
/// (`direct_call`, `NEOVM_JIT_DIRECT_CALL`). The stack is `[.. f a1 .. aN]`.
/// The residual stack is rooted across every path, as for the shim call;
/// the hit path ends in the continuation with the callee's value, the slow
/// and cold paths join, restore the root window and branch on their status
/// like the shim call's site.
#[allow(clippy::too_many_arguments)]
fn lower_direct_call_site(
    fb: &mut FunctionBuilder,
    pc: usize,
    rt: &RtCtx,
    site: super::direct_call::DirectSite,
    sym_v: ClifValue,
    words: DirectSiteWords,
    stack: &mut Vec<ClifValue>,
    reps: &[SlotRep],
    signal_exit: &mut Option<Block>,
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    deopt_sites: &mut Vec<PendingDeopt>,
) -> Result<(), CompileError> {
    let args_at = stack.len() - words.nargs;
    let args: SmallVec<[ClifValue; 6]> = stack[args_at..].iter().copied().collect();
    stack.truncate(args_at - 1);
    let saved = if stack.is_empty() {
        CondRoots::NONE
    } else {
        emit_model_roots_pre(fb, rt, stack, reps)
    };
    let exp_v = fb.ins().iconst(types::I64, words.expected as i64);
    let slot_v = fb.ins().iconst(types::I64, words.slot_ptr);
    let call = super::direct_call::emit_direct_bytecode_call(
        fb,
        rt,
        &site,
        &args,
        super::direct_call::DirectCallee::Symbol { sym_v, exp_v },
        slot_v,
    );
    let hot_done = call
        .hot_done
        .expect("a named direct call has its own hit end");
    // The slow and cold paths: the shim call site's tail.
    emit_cond_residual_roots_post(fb, rt, saved);
    let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
    let cont = fb.create_block();
    let ok = icmp_imm_p(fb, IntCC::Equal, call.status, STATUS_OK);
    fb.ins().brif(ok, cont, &[], se, &[]);
    // The hit: restore the root window, continue with the value.
    fb.switch_to_block(hot_done);
    fb.seal_block(hot_done);
    emit_cond_residual_roots_post(fb, rt, saved);
    fb.ins().jump(cont, &[]);
    fb.switch_to_block(cont);
    fb.seal_block(cont);
    stack.push(fb.use_var(call.result));
    // Release-point revalidation: the callee's leaf ran with this frame
    // suspended (it may have parked), so a leaf with inline dependencies
    // re-establishes them before using the result — resume-AFTER at `pc + 1`,
    // never re-executing the completed call.
    if let Some(epoch) = rt.release_epoch {
        let dsite = deopt_site(fb, pc + 1, handlers.len(), stack, reps, deopt_sites);
        emit_release_revalidation(fb, rt, epoch, dsite);
    }
    Ok(())
}

/// An `Op::Call` site lowered to a Bcall leaf.
#[derive(Clone, Copy)]
struct BcallLeafSite {
    /// The site's symbol (the frame and the reference call use it).
    sym: u32,
    /// The subr the symbol was bound to at compile time.
    expected: u64,
    /// The site's `SpecSlot` (JIT: its baked address), carrying the epoch
    /// and, from `bind_subr`, the symbol and the expected binding.
    slot_ptr: i64,
    nargs: usize,
    /// `Some(sym)` when the site's callee crossed a block boundary: the
    /// stack callee is checked against the symbol at run time, and a
    /// mismatch takes the plain generic call of the actual value (GNU reads
    /// the function cell every call), never the leaf. The check is the same
    /// one the ordinary `SubrGeneral` lowering emits for a guarded site.
    guarded_sym: Option<u32>,
}

/// Lower an `Op::Call` site to a Bcall leaf (design
/// `p1-2-builtin-intrinsics` §2.5 (a)). The stack is `[.. f a1 .. aN]`.
///
/// The hot path is one register-argument call of the leaf's Bcall
/// trampoline (its guard decides GNU `Bcall`'s steps are unobservable) and a
/// tag test: no argument spill, no residual roots, no frame, nothing stored.
/// A sentinel leaves through a cold exit:
///
/// * `LEAF_SIGNAL`: the leaf's undispatched signal. Spill the arguments,
///   root the residual, and call `neovm_jit_leaf_signal_frame`, which
///   pushes the frame today's shim would have pushed, dispatches (signal
///   hook, `handler-bind`, the debugger) and pops; then the site's signal
///   target.
/// * `LEAF_NEED_GENERIC`: a guard miss or a declined shape. Today's
///   `SubrGeneral` lowering, unchanged: spill, root,
///   `neovm_jit_call_subr_spec` (quit poll, re-validation, frame, depth,
///   the builtin), and on its own NEED_GENERIC the generic call on the
///   symbol.
///
/// Root-window records (`RootWinCarry`): the fast path stores nothing and
/// cannot start a nested activation, so the record is untouched across
/// it; each cold path starts from the site's record and the continuation
/// takes the meet of all of them.
#[allow(clippy::too_many_arguments)]
fn lower_bcall_leaf_site(
    fb: &mut FunctionBuilder,
    pc: usize,
    rt: &RtCtx,
    leaf: &'static crate::emacs_core::subr::leaf::LeafSpec,
    site: BcallLeafSite,
    stack: &mut Vec<ClifValue>,
    reps: &[SlotRep],
    signal_exit: &mut Option<Block>,
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    deopt_sites: &mut Vec<PendingDeopt>,
) -> Result<(), CompileError> {
    use super::leaf_abi;
    let n = site.nargs;
    let args_at = stack.len() - n;
    let args: SmallVec<[ClifValue; 4]> = stack[args_at..].iter().copied().collect();
    let func_val = stack[args_at - 1];
    stack.truncate(args_at - 1);
    let subr_spec = rt
        .refs
        .try_get(fb.func, Shim::CallSubrSpec)
        .ok_or(CompileError::UnsupportedOp("subr-spec-refs"))?;
    let tramp = leaf_abi::bcall_trampoline(leaf.id)
        .ok_or(CompileError::UnsupportedOp("bcall-leaf-trampoline"))?;
    let slots = leaf.entry_slots();

    // Hot path.
    let carry0 = rootwin_carry_snapshot();
    // A guarded site's callee reached the call as a block parameter: check
    // it against the site symbol before anything else, and send a mismatch
    // to the plain generic call of the actual value (GNU always calls
    // through the function cell).  This is the same run-time check the
    // ordinary `SubrGeneral` lowering emits for a guarded site.
    let callee_mismatch = if let Some(sym) = site.guarded_sym {
        // SAFETY: round-trip of interned ids stored in JIT lowering descriptors (peer seal N8).
        let bits = Value::from_sym_id(unsafe { neovm_value::intern::SymId::from_raw(sym) }).bits();
        let is_sym = icmp_imm_p(fb, IntCC::Equal, func_val, bits as i64);
        let hot = fb.create_block();
        let mismatch = fb.create_block();
        fb.ins().brif(is_sym, hot, &[], mismatch, &[]);
        fb.switch_to_block(hot);
        fb.seal_block(hot);
        Some(mismatch)
    } else {
        None
    };
    let mut sig = Signature::new(rt.refs.call_conv);
    sig.params.push(AbiParam::new(rt.ptr_ty)); // ctx
    sig.params.push(AbiParam::new(rt.ptr_ty)); // slot
    for _ in 0..slots {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));
    let sig = fb.import_signature(sig);
    let vmctx = fb.use_var(rt.vmctx_var);
    let slot_v = fb.ins().iconst(rt.ptr_ty, site.slot_ptr);
    let mut call_args: SmallVec<[ClifValue; 6]> = SmallVec::new();
    call_args.push(vmctx);
    call_args.push(slot_v);
    call_args.extend_from_slice(&args);
    while call_args.len() < 2 + slots {
        call_args.push(fb.ins().iconst(types::I64, Value::NIL.bits() as i64));
    }
    let callee = fb.ins().iconst(rt.ptr_ty, tramp as i64);
    let call = fb.ins().call_indirect(sig, callee, &call_args);
    let word = fb.inst_results(call)[0];
    let res = fb.declare_var(types::I64);
    fb.def_var(res, word);
    let cont = fb.create_block();
    let exit = fb.create_block();
    let tag = band_imm_p(fb, word, TAG_MASK as i64);
    let is_sentinel = icmp_imm_p(
        fb,
        IntCC::Equal,
        tag,
        leaf_abi::LEAF_SIGNAL & TAG_MASK as i64,
    );
    fb.ins().brif(is_sentinel, exit, &[], cont, &[]);

    // Cold exit: discriminate exact sentinel words; any other 0b001 word
    // (such as allocator-internal DEAD poison) falls back to `cont` rather
    // than masquerading as a signal or generic decline.
    fb.switch_to_block(exit);
    fb.seal_block(exit);
    fb.set_cold_block(exit);
    let check_signal = fb.create_block();
    let signal_blk = fb.create_block();
    let reference = fb.create_block();
    let need_generic = icmp_imm_p(fb, IntCC::Equal, word, leaf_abi::LEAF_NEED_GENERIC);
    fb.ins()
        .brif(need_generic, reference, &[], check_signal, &[]);
    fb.switch_to_block(check_signal);
    fb.seal_block(check_signal);
    fb.set_cold_block(check_signal);
    let is_signal = icmp_imm_p(fb, IntCC::Equal, word, leaf_abi::LEAF_SIGNAL);
    fb.ins().brif(is_signal, signal_blk, &[], cont, &[]);

    // Materialized per cold exit: the hot path carries no call-buffer
    // address/arity/result setup for any site, guarded or not.
    let spill_args = |fb: &mut FunctionBuilder| {
        for (i, &v) in args.iter().enumerate() {
            fb.ins()
                .stack_store(rt.ptr_ty, v, rt.call_args_slot, (i * 8) as i32);
        }
        (
            fb.ins().stack_addr(rt.ptr_ty, rt.call_args_slot, 0),
            fb.ins().iconst(types::I64, n as i64),
            fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0),
        )
    };
    let load_result = |fb: &mut FunctionBuilder| {
        fb.ins()
            .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0)
    };

    // Cold: the leaf signalled. Its frame, then dispatch, then the site's
    // signal target.
    fb.switch_to_block(signal_blk);
    fb.seal_block(signal_blk);
    fb.set_cold_block(signal_blk);
    let (args_addr, n_val, out_addr) = spill_args(fb);
    let saved = if stack.is_empty() {
        CondRoots::NONE
    } else {
        emit_model_roots_pre(fb, rt, stack, reps)
    };
    let mut frame_sig = Signature::new(rt.refs.call_conv);
    frame_sig.params.push(AbiParam::new(rt.ptr_ty)); // ctx
    frame_sig.params.push(AbiParam::new(types::I64)); // sym
    frame_sig.params.push(AbiParam::new(rt.ptr_ty)); // args
    frame_sig.params.push(AbiParam::new(types::I64)); // nargs
    frame_sig.params.push(AbiParam::new(rt.ptr_ty)); // out
    frame_sig.returns.push(AbiParam::new(types::I64));
    let frame_sig = fb.import_signature(frame_sig);
    let frame_shim = fb.ins().iconst(
        rt.ptr_ty,
        super::neovm_jit_leaf_signal_frame as *const u8 as i64,
    );
    let vmctx_sig = fb.use_var(rt.vmctx_var);
    let sym_v = fb.ins().iconst(types::I64, site.sym as i64);
    let frame_call = fb.ins().call_indirect(
        frame_sig,
        frame_shim,
        &[vmctx_sig, sym_v, args_addr, n_val, out_addr],
    );
    let frame_status = fb.inst_results(frame_call)[0];
    emit_cond_residual_roots_post(fb, rt, saved);
    let carry_signal = rootwin_carry_snapshot();
    let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
    let signal_ok = fb.create_block();
    let ok = icmp_imm_p(fb, IntCC::Equal, frame_status, STATUS_OK);
    fb.ins().brif(ok, signal_ok, &[], se, &[]);
    fb.switch_to_block(signal_ok);
    fb.seal_block(signal_ok);
    fb.set_cold_block(signal_ok);
    let value = load_result(fb);
    fb.def_var(res, value);
    fb.ins().jump(cont, &[]);

    // Cold: the reference protocol -- today's SubrGeneral lowering.
    fb.switch_to_block(reference);
    fb.seal_block(reference);
    fb.set_cold_block(reference);
    rootwin_carry_restore(&carry0);
    let (args_addr, n_val, out_addr) = spill_args(fb);
    let saved = if stack.is_empty() {
        CondRoots::NONE
    } else {
        emit_model_roots_pre(fb, rt, stack, reps)
    };
    let vmctx_ref = fb.use_var(rt.vmctx_var);
    let sym_v = fb.ins().iconst(types::I64, site.sym as i64);
    let exp_v = fb.ins().iconst(types::I64, site.expected as i64);
    let slot_v = fb.ins().iconst(rt.ptr_ty, site.slot_ptr);
    let ref_call = fb.ins().call(
        subr_spec,
        &[vmctx_ref, sym_v, exp_v, slot_v, args_addr, n_val, out_addr],
    );
    let ref_status = fb.inst_results(ref_call)[0];
    emit_cond_residual_roots_post(fb, rt, saved);
    let se_ref = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
    let ref_ok = fb.create_block();
    let ref_check = fb.create_block();
    let ok = icmp_imm_p(fb, IntCC::Equal, ref_status, STATUS_OK);
    fb.ins().brif(ok, ref_ok, &[], ref_check, &[]);
    fb.switch_to_block(ref_check);
    fb.seal_block(ref_check);
    fb.set_cold_block(ref_check);
    let generic = fb.create_block();
    let need_gen = fb
        .ins()
        .icmp_imm_u(IntCC::Equal, ref_status, STATUS_NEED_GENERIC);
    fb.ins().brif(need_gen, generic, &[], se_ref, &[]);
    // The generic call on the symbol (fset/advice/overrides take effect).
    fb.switch_to_block(generic);
    fb.seal_block(generic);
    fb.set_cold_block(generic);
    let carry_ref = rootwin_carry_snapshot();
    let saved_gen = if stack.is_empty() {
        CondRoots::NONE
    } else {
        emit_model_roots_pre(fb, rt, stack, reps)
    };
    let vmctx_gen = fb.use_var(rt.vmctx_var);
    let call = rt.refs.get(fb.func, Shim::Call);
    let gen_call = fb
        .ins()
        .call(call, &[vmctx_gen, func_val, args_addr, n_val, out_addr]);
    let gen_status = fb.inst_results(gen_call)[0];
    emit_cond_residual_roots_post(fb, rt, saved_gen);
    rootwin_carry_meet(&carry_ref);
    let se_gen = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
    let gen_ok = fb.create_block();
    let ok = icmp_imm_p(fb, IntCC::Equal, gen_status, STATUS_OK);
    fb.ins().brif(ok, gen_ok, &[], se_gen, &[]);
    fb.switch_to_block(gen_ok);
    fb.seal_block(gen_ok);
    fb.set_cold_block(gen_ok);
    let value = load_result(fb);
    fb.def_var(res, value);
    fb.ins().jump(cont, &[]);
    fb.switch_to_block(ref_ok);
    fb.seal_block(ref_ok);
    fb.set_cold_block(ref_ok);
    let value = load_result(fb);
    fb.def_var(res, value);
    fb.ins().jump(cont, &[]);
    let carry_ref_ok = rootwin_carry_snapshot();

    // Cold: a guarded site's callee is not the site symbol.  GNU reads the
    // function cell every call, so the actual callee value is called
    // generically -- the same protocol the reference path's NEED_GENERIC
    // takes -- never the leaf and never the subr reference path.
    if let Some(mismatch) = callee_mismatch {
        fb.switch_to_block(mismatch);
        fb.seal_block(mismatch);
        fb.set_cold_block(mismatch);
        rootwin_carry_restore(&carry0);
        let (args_addr, n_val, out_addr) = spill_args(fb);
        let carry_mismatch = rootwin_carry_snapshot();
        let saved_mismatch = if stack.is_empty() {
            CondRoots::NONE
        } else {
            emit_model_roots_pre(fb, rt, stack, reps)
        };
        let vmctx_mismatch = fb.use_var(rt.vmctx_var);
        let call = rt.refs.get(fb.func, Shim::Call);
        let mismatch_call = fb.ins().call(
            call,
            &[vmctx_mismatch, func_val, args_addr, n_val, out_addr],
        );
        let mismatch_status = fb.inst_results(mismatch_call)[0];
        emit_cond_residual_roots_post(fb, rt, saved_mismatch);
        rootwin_carry_meet(&carry_mismatch);
        let se_mismatch = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
        let mismatch_ok = fb.create_block();
        let ok = icmp_imm_p(fb, IntCC::Equal, mismatch_status, STATUS_OK);
        fb.ins().brif(ok, mismatch_ok, &[], se_mismatch, &[]);
        fb.switch_to_block(mismatch_ok);
        fb.seal_block(mismatch_ok);
        fb.set_cold_block(mismatch_ok);
        let value = load_result(fb);
        fb.def_var(res, value);
        fb.ins().jump(cont, &[]);
    }

    // The continuation: every path's store history met.
    if callee_mismatch.is_some() {
        // The mismatch path was emitted last; fold the reference path's
        // state back in along with the signal and hot paths.
        rootwin_carry_meet(&carry_ref_ok);
    }
    rootwin_carry_meet(&carry_signal);
    rootwin_carry_meet(&carry0);
    fb.switch_to_block(cont);
    fb.seal_block(cont);
    stack.push(fb.use_var(res));
    // Release-point revalidation: the hot trampoline is call-free by ABI, but
    // the cold signal frame and the reference/generic protocol calls are not,
    // and every history joins this continuation — so one check covers them
    // all (resume-AFTER at `pc + 1`, never re-executing the completed call).
    if let Some(epoch) = rt.release_epoch {
        let dsite = deopt_site(fb, pc + 1, handlers.len(), stack, reps, deopt_sites);
        emit_release_revalidation(fb, rt, epoch, dsite);
    }
    leaf_abi::note_bcall_site(leaf.id);
    Ok(())
}

/// The per-leaf cells a precise-deopt exit writes through before returning
/// [`STATUS_DEOPT_AT`]: the failing op's bytecode index, the live operand
/// stack depth (the values themselves go to the spill buffer), and the number
/// of condition frames this frame had registered at that point. `Cell` makes
/// the native interior writes legal. The enclosing !Send/!Sync CompiledLeaf
/// confines its scratch to one mutator, which consumes these values immediately
/// after the native call returns.
///
/// Two trailing cells carry what a cold block knows beyond the framestate
/// (P2.0 §3.4; the offsets of the first three never move, so the AOT
/// sidecar's per-cell addresses stay valid):
///
/// * `reason`: the [`DeoptCause`](super::super::reopt::DeoptCause) a cold
///   block stores through
///   [`reason_code`](super::super::reopt::DeoptCause::reason_code), or
///   [`Self::NO_REASON`]. The deopt hook reads it before classifying from
///   the op, and classifies only when it is unset.
/// * `chain`: the index of the inlined-frame chain the deopt resumes, or
///   [`Self::SINGLE_FRAME`] for a single-frame site (today's format).
///
/// The cells are per leaf and reused across deopts, so a value one deopt
/// left would be read by the next. [`Self::new`] starts them unset and
/// [`Self::take_reason_and_chain`] (the only reader) resets them: a cold
/// block or AOT code that never stores them then reads as unset.
#[repr(C)]
pub(crate) struct DeoptCells {
    pub(crate) pc: core::cell::Cell<i64>,
    pub(crate) depth: core::cell::Cell<i64>,
    pub(crate) handlers: core::cell::Cell<i64>,
    pub(crate) reason: core::cell::Cell<i64>,
    pub(crate) chain: core::cell::Cell<i64>,
}

// The unshared allocation may move before publication. Once published to a
// leaf, generated code writes these cells only on that leaf's owning mutator.
static_assertions::assert_impl_all!(DeoptCells: Send);
static_assertions::assert_not_impl_any!(DeoptCells: Sync);

impl DeoptCells {
    /// `reason`'s unset value: the hook classifies the deopt from its op.
    #[doc(hidden)]
    pub const NO_REASON: i64 = 0;
    /// `chain`'s value for a single-frame deopt.
    #[doc(hidden)]
    pub const SINGLE_FRAME: i64 = -1;
    /// Byte offsets of the cells (the layout golden test pins them).
    #[doc(hidden)]
    pub const OFF_PC: usize = 0;
    #[doc(hidden)]
    pub const OFF_DEPTH: usize = 8;
    #[doc(hidden)]
    pub const OFF_HANDLERS: usize = 16;
    #[doc(hidden)]
    pub const OFF_REASON: usize = 24;
    #[doc(hidden)]
    pub const OFF_CHAIN: usize = 32;

    /// Fresh cells: every leaf, JIT or AOT, starts here.
    #[doc(hidden)]
    pub fn new() -> Self {
        DeoptCells {
            pc: core::cell::Cell::new(0),
            depth: core::cell::Cell::new(0),
            handlers: core::cell::Cell::new(0),
            reason: core::cell::Cell::new(Self::NO_REASON),
            chain: core::cell::Cell::new(Self::SINGLE_FRAME),
        }
    }

    /// Read `reason` and `chain` for the deopt being consumed, and reset
    /// both, so the next deopt of this leaf reads only what its own cold
    /// block stored.
    #[doc(hidden)]
    pub fn take_reason_and_chain(&self) -> (Option<super::super::reopt::DeoptCause>, Option<u32>) {
        let reason = self.reason.replace(Self::NO_REASON);
        let chain = self.chain.replace(Self::SINGLE_FRAME);
        (
            super::super::reopt::DeoptCause::from_reason_code(reason),
            u32::try_from(chain).ok(),
        )
    }
}

const _: () = {
    assert!(core::mem::size_of::<DeoptCells>() == 40);
    assert!(core::mem::offset_of!(DeoptCells, pc) == DeoptCells::OFF_PC);
    assert!(core::mem::offset_of!(DeoptCells, depth) == DeoptCells::OFF_DEPTH);
    assert!(core::mem::offset_of!(DeoptCells, handlers) == DeoptCells::OFF_HANDLERS);
    assert!(core::mem::offset_of!(DeoptCells, reason) == DeoptCells::OFF_REASON);
    assert!(core::mem::offset_of!(DeoptCells, chain) == DeoptCells::OFF_CHAIN);
};

/// A block-local virtual cons, reconstructed only on a precise deopt exit.
/// The allocator does not collect; all operands and previously reconstructed
/// objects remain valid until the complete interpreter stack is installed.
pub(crate) struct ConsReconstruction {
    slots: Vec<usize>,
    car: (ClifValue, bool),
    cdr: (ClifValue, bool),
    allocator: FuncRef,
}

/// A precise-deopt exit block queued at a guard-emitting op: created (and
/// targeted by that op's guards) during lowering, filled after the bytecode
/// block terminates. Captures the op's index and the operand stack snapshot
/// from BEFORE the op popped its operands — the interpreter reruns the
/// failing op itself.
pub(crate) struct PendingDeopt {
    cons_rebuilds: Vec<ConsReconstruction>,
    /// Frozen selected Opt reconstruction at one exact guard/source point.
    /// Threading: compiler-local immutable SSA names, never runtime metadata.
    pub(super) sink_cold: Option<super::sink_cold_snapshot::SinkColdSnapshot>,
    pub(crate) block: Block,
    pub(crate) pc: usize,
    pub(crate) handlers_len: usize,
    /// The framestate of the INLINED region this site sits in, if any: a
    /// deopt there resumes the interpreter at the call the region replaced,
    /// with the caller's pre-call stack, and re-runs the whole call.
    pub(crate) region: Option<RegionDeopt>,
    pub(crate) stack: Vec<ClifValue>,
    /// Per-slot representation snapshot: a [`SlotRep::RawFixnum`] slot holds
    /// an untagged i64 and is retagged in the cold deopt block before the
    /// framestate spill, since `run_resumed_frame` reads them back as tagged
    /// `Value`s.
    pub(crate) reps: Vec<SlotRep>,
    /// Compile-local chain/cause stores, absent on the legacy emission path.
    pub(crate) inline: Option<super::inline_frames::InlineDeoptWrite>,
}

impl PendingDeopt {
    /// Whether the snapshot holds an unboxed float, which its cold block
    /// will box.
    #[doc(hidden)]
    pub fn holds_flonum(&self) -> bool {
        self.reps.iter().any(|rep| rep.is_flonum())
    }
}

/// What a deopt inside an inlined region resumes with: the caller's operand
/// stack as it stood before the call (its residual, the callee object, and
/// the arguments), and the caller pc of that call. Captured once at region
/// entry — the region's own code never touches those slots, and re-reading
/// the argument slots later would be wrong anyway, since a callee may
/// `setq` its own parameter.
#[derive(Clone)]
pub(crate) struct RegionDeopt {
    pub(crate) call_site_pc: usize,
    pub(crate) stack: Vec<ClifValue>,
    pub(crate) reps: Vec<SlotRep>,
    /// Immutable compiler snapshot; it caches no running mutator state.
    pub(crate) chain: Option<super::inline_frames::ChainRegion>,
}

thread_local! {
    /// The region the lowering is inside, for every `deopt_site` it makes.
    static ACTIVE_REGION: std::cell::RefCell<Option<RegionDeopt>> =
        const { std::cell::RefCell::new(None) };
}

/// Enter (or leave) an inlined region for the ops lowered next.
pub(crate) fn set_active_region(region: Option<RegionDeopt>) {
    ACTIVE_REGION.with(|r| *r.borrow_mut() = region);
}

/// Teardown may run while TLS is borrowed or already being destroyed.
pub(crate) fn clear_active_region_on_scope_drop() {
    drop(neovm_value::tls_scope::TlsScope::restore(
        &ACTIVE_REGION,
        None,
    ));
}

/// The call site of the region the lowering is inside, if any.
pub(crate) fn active_region_call_site() -> Option<usize> {
    ACTIVE_REGION.with(|r| r.borrow().as_ref().map(|region| region.call_site_pc))
}

/// Check, at a spliced region's first op, that the callee slot still holds the
/// object whose body was spliced — and deopt to the call if it does not.
///
/// The constant-propagation that picked the site is a SELECTION heuristic, not
/// a proof: it does not model jump-table edges, so a block reachable only
/// through a `Switch` can inherit a callee tag from an unrelated predecessor.
/// The baseline's own `Op::Call` speculation answers this the same way — bake
/// the expected callee, re-check it at run time — and here the deopt it needs
/// already exists, since a region deopt replays the whole call.
///
/// Must be called with `set_active_region` already set for this region, so the
/// site it queues carries the region's framestate.
pub(crate) fn emit_region_entry_guard(
    fb: &mut FunctionBuilder,
    region: &super::super::inline::InlineRegion,
    handlers_len: usize,
    stack: &[ClifValue],
    reps: &[SlotRep],
    pending: &mut Vec<PendingDeopt>,
) -> Result<(), CompileError> {
    // `frame_base` came from the UNFUSED caller's depths and `stack` is the
    // FUSED lowering's; they agree only because every region is exactly
    // stack-neutral. If they ever disagree the slot below names something other
    // than the callee, so refuse to compile rather than guard the wrong slot —
    // or, worse, emit no guard at all.
    if region.frame_base == 0 || stack.len() != region.frame_base + region.nargs {
        return Err(CompileError::UnsupportedOp("inline-region-depth"));
    }
    // The callee object sits one slot below the first argument.
    let slot = region.frame_base - 1;
    let (v, raw) = (stack[slot], reps[slot] == SlotRep::RawFixnum);
    let dsite = deopt_site(fb, region.call_site_pc, handlers_len, stack, reps, pending);
    // A raw slot holds an untagged fixnum, which is never a bytecode object:
    // retagging makes the comparison false, so such a site simply deopts.
    let v = if raw {
        retag_fixnum(fb, v)
    } else if reps[slot] == SlotRep::Bool {
        tagged_bool_view(fb, v)
    } else {
        v
    };
    let expected = fb.ins().iconst(types::I64, region.callee_bits as i64);
    let same = fb.ins().icmp(IntCC::Equal, v, expected);
    emit_guard(fb, dsite, same);
    Ok(())
}

/// Queue (and return) the precise-deopt block for the guard-emitting op at
/// bytecode index `pc`, capturing the pre-op operand stack + its slot
/// representations.
pub(crate) fn deopt_site(
    fb: &mut FunctionBuilder,
    pc: usize,
    handlers_len: usize,
    stack: &[ClifValue],
    reps: &[SlotRep],
    pending: &mut Vec<PendingDeopt>,
) -> Block {
    let block = fb.create_block();
    let region = ACTIVE_REGION.with(|r| r.borrow().clone());
    // `pc` indexes the ops being LOWERED, which after inlining is the fused
    // body — but a deopt resumes the interpreter in the original one, so an
    // unmapped fused index would be a wrong-instruction (or out-of-range)
    // resume. Inside a region the region supplies the call's own pc instead.
    let pc = match (&region, super::super::inline::active_fused()) {
        (Some(_), _) | (None, None) => pc,
        // Total over every lowered pc: `fuse_calls` refuses a body whose
        // inverse map does not cover its ops.
        (None, Some(fused)) => {
            debug_assert!(
                fused.caller_pc(pc).is_some(),
                "fused pc {pc} has no caller pc"
            );
            fused.caller_pc(pc).unwrap_or(pc)
        }
    };
    pending.push(PendingDeopt {
        cons_rebuilds: Vec::new(),
        sink_cold: None,
        block,
        pc,
        handlers_len,
        region,
        stack: stack.to_vec(),
        reps: reps.to_vec(),
        inline: None,
    });
    super::inline_frames::plan_deopt(pc, pending.last_mut().expect("just pushed"));
    block
}

/// How the precise-deopt blocks reach the leaf's deopt cells + spill buffer.
///
/// JIT (`Baked`): the four base addresses are stable Box pointers baked as
/// `iconst` LAZILY inside each cold deopt block (zero hot-path cost — the
/// pre-sidecar behavior). AOT (`Sidecar`): the bases are session-specific, so
/// they are LOADED from the per-thread `LeafSidecar` ONCE in the entry block
/// (which dominates the cold blocks) and shared as CLIF values. Splitting the
/// two keeps the JIT's CLIF unchanged (audit: hoisting the iconsts to the entry
/// block was a minor hot-path regression for JIT leaves with deopt sites).
#[derive(Clone, Copy)]
pub(crate) enum DeoptRefs {
    /// JIT: raw Box addresses, iconst'd lazily in each cold deopt block.
    Baked {
        spill_base: i64,
        meta_pc: i64,
        meta_depth: i64,
        meta_handlers: i64,
    },
    /// AOT: entry-block CLIF values loaded from the sidecar (dominate the cold
    /// blocks, so reused directly).
    Sidecar {
        spill_base: ClifValue,
        meta_pc: ClifValue,
        meta_depth: ClifValue,
        meta_handlers: ClifValue,
    },
}

thread_local! {
    /// IR-size facts of the most recent baseline compile on this thread —
    /// `(clif insts, blocks, deopt sites, deopt snapshot slots)` — read by
    /// `stats::record_compile` for its per-compile trace line. Diagnostic only.
    pub(crate) static LAST_IR_STATS: core::cell::Cell<(u32, u32, u32, u32)> =
        const { core::cell::Cell::new((0, 0, 0, 0)) };
}

/// Fill the precise-deopt blocks queued within one bytecode block: spill the
/// captured live stack, record pc/depth/handler-count, and return
/// [`STATUS_DEOPT_AT`]. For `Baked` (JIT) the base addresses are iconst'd HERE in
/// the cold block (off the hot path); for `Sidecar` (AOT) they are the
/// entry-block loaded values.
///
/// A flonum in a snapshot is boxed HERE, in the cold block, with the
/// representation known at compile time (`float_boxer` is the body's
/// `make_float` ref, present whenever a float site exists), before the spill
/// write — so the runtime framestate stays all-tagged, and nothing allocates
/// between the spill write and its readback. Aliases of one result share one
/// box. A snapshot at op `i` is entered only at op `i`: a box made at a later
/// op has not run yet, and one made earlier already turned the aliases
/// `Tagged` before the snapshot was taken, so a cold box never duplicates an
/// identity that escaped.
pub(crate) fn emit_pending_deopts(
    fb: &mut FunctionBuilder,
    refs: DeoptRefs,
    pending: &mut Vec<PendingDeopt>,
    float_boxer: Option<&RtRefs>,
    abi: super::LeafAbi,
) {
    LAST_IR_STATS.with(|c| {
        let (i, b, sites, slots) = c.get();
        let add_slots: usize = pending.iter().map(|pd| pd.stack.len()).sum();
        c.set((
            i,
            b,
            sites.saturating_add(pending.len() as u32),
            slots.saturating_add(add_slots as u32),
        ));
    });
    let cold = super::cold_exits::ColdSpan::begin(fb);
    // `NEOVM_JIT_COLD_EXITS=share`: the cell stores and the return live in
    // one tail per function. Created here, between filled blocks.
    let tail = if pending.is_empty() {
        None
    } else {
        super::cold_exits::shared_deopt_tail(fb, |fb| deopt_tail(fb, refs, abi))
    };
    for pd in pending.drain(..) {
        fb.switch_to_block(pd.block);
        fb.seal_block(pd.block);
        super::cold_exits::mark_exit_cold(fb, pd.block, super::cold_exits::ColdExit::Deopt);
        if let Some(write) = &pd.inline {
            write.emit(fb);
        }
        // Materialize the four bases. For Baked, the iconsts live in THIS cold
        // block (the original JIT placement); for Sidecar they are entry values.
        // A site that jumps to the shared tail needs only the spill base.
        let (spill_base, metas) = match refs {
            DeoptRefs::Baked {
                spill_base,
                meta_pc,
                meta_depth,
                meta_handlers,
            } => (
                fb.ins().iconst(types::I64, spill_base),
                tail.is_none().then(|| {
                    (
                        fb.ins().iconst(types::I64, meta_pc),
                        fb.ins().iconst(types::I64, meta_depth),
                        fb.ins().iconst(types::I64, meta_handlers),
                    )
                }),
            ),
            DeoptRefs::Sidecar {
                spill_base,
                meta_pc,
                meta_depth,
                meta_handlers,
            } => (spill_base, Some((meta_pc, meta_depth, meta_handlers))),
        };
        // Inside an inlined region the interpreter must resume at the CALL,
        // with the stack the caller had before it — the region's own operand
        // stack means nothing to it.
        let (pc, stack, reps) = match &pd.region {
            Some(region) if region.chain.is_some() => {
                (pd.pc, pd.stack.as_slice(), pd.reps.as_slice())
            }
            Some(region) => (
                region.call_site_pc,
                region.stack.as_slice(),
                region.reps.as_slice(),
            ),
            None => (pd.pc, pd.stack.as_slice(), pd.reps.as_slice()),
        };
        // Baseline sites borrow their snapshots unchanged. Only a virtual
        // cons needs a mutable copy; its aliases share one reconstructed cell.
        let mut stack = std::borrow::Cow::Borrowed(stack);
        for cons in &pd.cons_rebuilds {
            let tag = |fb: &mut FunctionBuilder, (v, raw)| {
                if raw { retag_fixnum(fb, v) } else { v }
            };
            let car = tag(fb, cons.car);
            let cdr = tag(fb, cons.cdr);
            let call = fb.ins().call(cons.allocator, &[car, cdr]);
            let value = fb.inst_results(call)[0];
            for &slot in &cons.slots {
                debug_assert_eq!(reps[slot], SlotRep::Tagged);
                stack.to_mut()[slot] = value;
            }
        }
        debug_assert!(
            pd.region.is_none() || !reps.iter().any(|rep| rep.is_flonum()),
            "a region's framestate is materialized at its entry"
        );
        let mut boxed: SmallVec<[(ClifValue, ClifValue); 8]> = SmallVec::new();
        for (j, &v) in stack.iter().enumerate() {
            // Retag raw fixnum slots (and box flonums) in the COLD deopt
            // block (zero hot-path cost): the framestate is read back as
            // tagged Values by run_resumed_frame.
            let tagged = snapshot_slot_tagged(fb, float_boxer, &mut boxed, v, reps[j], true);
            fb.ins()
                .store(MemFlagsData::trusted(), tagged, spill_base, (j * 8) as i32);
        }
        if let Some(tail) = tail {
            let pc_v = fb.ins().iconst(types::I64, pc as i64);
            let depth_v = fb.ins().iconst(types::I64, stack.len() as i64);
            let h_v = fb.ins().iconst(types::I64, pd.handlers_len as i64);
            fb.ins().jump(
                tail,
                &[
                    BlockArg::Value(pc_v),
                    BlockArg::Value(depth_v),
                    BlockArg::Value(h_v),
                ],
            );
            continue;
        }
        let (meta_pc, meta_depth, meta_handlers) =
            metas.expect("a site without the shared tail materializes the cells");
        let pc_v = fb.ins().iconst(types::I64, pc as i64);
        fb.ins().store(MemFlagsData::trusted(), pc_v, meta_pc, 0);
        let depth_v = fb.ins().iconst(types::I64, stack.len() as i64);
        fb.ins()
            .store(MemFlagsData::trusted(), depth_v, meta_depth, 0);
        let h_v = fb.ins().iconst(types::I64, pd.handlers_len as i64);
        fb.ins()
            .store(MemFlagsData::trusted(), h_v, meta_handlers, 0);
        super::reg_abi::emit_leaf_return(fb, abi, None, None, STATUS_DEOPT_AT);
    }
    cold.end(fb, None);
}

/// Build the function's shared precise-deopt tail
/// (`NEOVM_JIT_COLD_EXITS=share`): `(pc, depth, handlers)` block parameters
/// stored in the leaf's cells, then [`STATUS_DEOPT_AT`] through the entry's
/// `abi`. Every site has spilled its framestate before it jumps here. The
/// tail is left unsealed:
/// its predecessors arrive with every later site, and the builder seals all
/// blocks at the end (it reads no variable, so sealing late changes
/// nothing). Must be called between filled blocks.
fn deopt_tail(fb: &mut FunctionBuilder, refs: DeoptRefs, abi: super::LeafAbi) -> Block {
    let tail = fb.create_block();
    let pc_v = fb.append_block_param(tail, types::I64);
    let depth_v = fb.append_block_param(tail, types::I64);
    let h_v = fb.append_block_param(tail, types::I64);
    fb.switch_to_block(tail);
    let (meta_pc, meta_depth, meta_handlers) = match refs {
        DeoptRefs::Baked {
            meta_pc,
            meta_depth,
            meta_handlers,
            ..
        } => (
            fb.ins().iconst(types::I64, meta_pc),
            fb.ins().iconst(types::I64, meta_depth),
            fb.ins().iconst(types::I64, meta_handlers),
        ),
        DeoptRefs::Sidecar {
            meta_pc,
            meta_depth,
            meta_handlers,
            ..
        } => (meta_pc, meta_depth, meta_handlers),
    };
    fb.ins().store(MemFlagsData::trusted(), pc_v, meta_pc, 0);
    fb.ins()
        .store(MemFlagsData::trusted(), depth_v, meta_depth, 0);
    fb.ins()
        .store(MemFlagsData::trusted(), h_v, meta_handlers, 0);
    super::reg_abi::emit_leaf_return(fb, abi, None, None, STATUS_DEOPT_AT);
    tail
}

/// Build the [`DeoptRefs`] for this leaf.
///
/// JIT (`aot=false`) → `DeoptRefs::Baked` with the raw Box addresses: NOTHING is
/// emitted in the entry block; `emit_pending_deopts` iconst's them lazily inside
/// each cold deopt block (the original placement — no hot-path cost).
///
/// AOT (`aot=true`) → `DeoptRefs::Sidecar` with the bases LOADED from the
/// per-thread `LeafSidecar` in the ENTRY block (so they dominate the cold blocks
/// and are shared). MUST be called with `fb` in the entry block. Gated on
/// `has_precise_deopt`: a body with no precise-deopt site never reaches
/// `emit_pending_deopts`, and the `sidecar` may even be null (the raw-entry
/// pure-leaf path), so emit nothing/zero placeholders and dereference no sidecar.
#[allow(clippy::too_many_arguments)]
pub(crate) fn materialize_deopt_refs(
    fb: &mut FunctionBuilder,
    ptr_ty: Type,
    aot: bool,
    has_precise_deopt: bool,
    sidecar: Option<ClifValue>,
    spill_base_addr: i64,
    meta_pc_addr: i64,
    meta_depth_addr: i64,
    meta_handlers_addr: i64,
) -> DeoptRefs {
    if !aot {
        // JIT: defer the address iconsts to the cold deopt blocks. No entry-block
        // codegen here at all — keeps the hot path byte-identical to pre-sidecar.
        return DeoptRefs::Baked {
            spill_base: spill_base_addr,
            meta_pc: meta_pc_addr,
            meta_depth: meta_depth_addr,
            meta_handlers: meta_handlers_addr,
        };
    }
    if has_precise_deopt {
        let sc = sidecar.expect("AOT precise-deopt lowering requires the sidecar param");
        let load = |fb: &mut FunctionBuilder, off: i32| {
            fb.ins().load(ptr_ty, MemFlagsData::trusted(), sc, off)
        };
        DeoptRefs::Sidecar {
            spill_base: load(fb, LeafSidecar::OFF_SPILL_BASE),
            meta_pc: load(fb, LeafSidecar::OFF_META_PC),
            meta_depth: load(fb, LeafSidecar::OFF_META_DEPTH),
            meta_handlers: load(fb, LeafSidecar::OFF_META_HANDLERS),
        }
    } else {
        // AOT, no precise deopt: bases unused (pending is empty). Zero
        // placeholders, never a sidecar deref (sidecar may be null here).
        let z = fb.ins().iconst(ptr_ty, 0);
        DeoptRefs::Sidecar {
            spill_base: z,
            meta_pc: z,
            meta_depth: z,
            meta_handlers: z,
        }
    }
}

/// A handler-dispatch block queued at a `STATUS_SIGNAL` site inside a
/// protected extent: created (and branched to) at the site, filled after the
/// current bytecode block terminates by [`emit_pending_dispatches`]. Carries
/// the static handler list active at the site and the live operand-stack
/// snapshot (the site's SSA values dominate the dispatch block — it is their
/// only successor on the signal edge).
pub(crate) struct PendingDispatch {
    pub(crate) block: Block,
    pub(crate) handlers: Vec<HandlerStatic>,
    pub(crate) stack: Vec<ClifValue>,
    /// `stack`'s slot representations: never [`SlotRep::RawFixnum`] (every
    /// signal site runs after the raw retag).
    pub(crate) reps: Vec<SlotRep>,
}

/// Where a `STATUS_SIGNAL` site should branch: with no active handlers, the
/// shared signal-exit block (today's behavior); inside a protected extent, a
/// per-site dispatch block that will call the match shim.
pub(crate) fn signal_target_for_site(
    fb: &mut FunctionBuilder,
    signal_exit: &mut Option<Block>,
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    stack: &[ClifValue],
    reps: &[SlotRep],
) -> Block {
    if handlers.is_empty() {
        return *signal_exit.get_or_insert_with(|| fb.create_block());
    }
    let block = fb.create_block();
    let reps = &reps[..stack.len()];
    debug_assert!(
        !reps.contains(&SlotRep::RawFixnum),
        "signal snapshots are taken after the raw retag"
    );
    pending.push(PendingDispatch {
        block,
        handlers: handlers.to_vec(),
        stack: stack.to_vec(),
        reps: reps.to_vec(),
    });
    block
}

/// Fill the dispatch blocks queued by [`signal_target_for_site`] within one
/// bytecode block (called after its terminator, when the builder can switch
/// blocks). Each dispatch: root the live operand stack (the match shim can run
/// lisp — unwind-protect cleanups, handler-bind handlers, signal hooks — and
/// GC), call the match shim, and map the returned ordinal (`m` misses from the
/// innermost handler; -1 = propagate) onto the statically known handler
/// targets: re-materialize the handler's entry stack (the current model values
/// below its push depth + the error value the shim wrote through the result
/// slot) and jump to its block.
///
/// A flonum in the snapshot is not rooted (it holds no reference) and is
/// boxed in each hit block, AFTER the match shim — which may run Lisp and
/// collect — so no box crosses a safe point; aliases share one box.
pub(crate) fn emit_pending_dispatches(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    signal_exit: &mut Option<Block>,
    vars: &[Variable],
    block_for: &HashMap<usize, Block>,
    entry_handlers: &HashMap<usize, Vec<HandlerStatic>>,
    pending: &mut Vec<PendingDispatch>,
    deopt_sites: &mut Vec<PendingDeopt>,
) -> Result<(), CompileError> {
    let cold = super::cold_exits::ColdSpan::begin(fb);
    for pd in pending.drain(..) {
        fb.switch_to_block(pd.block);
        fb.seal_block(pd.block);
        super::cold_exits::mark_exit_cold(fb, pd.block, super::cold_exits::ColdExit::Dispatch);
        // Emitted after the whole bytecode block, but ENTERED from the signal
        // edge of one earlier site: the store record as it stands now belongs
        // to the block's end, not to that site (a fast path that stored
        // nothing, a later site that did). A join with a different store
        // history — rule 3 on `RootWinCarry`. Cold code; nothing to save.
        rootwin_carry_reset();
        let saved = if pd.stack.is_empty() {
            CondRoots::NONE
        } else {
            emit_model_roots_pre(fb, rt, &pd.stack, &pd.reps)
        };
        let vmctx = fb.use_var(rt.vmctx_var);
        let ours = fb.ins().iconst(types::I64, pd.handlers.len() as i64);
        let out_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0);
        let match_handler = rt.refs.get(fb.func, Shim::MatchHandler);
        let call = fb.ins().call(match_handler, &[vmctx, ours, out_addr]);
        let idx = fb.inst_results(call)[0];
        emit_cond_residual_roots_post(fb, rt, saved);
        // Compare chain over the (small) static handler list: shim ordinal
        // m counts misses from the top, so m maps to handlers[len-1-m].
        let k = pd.handlers.len();
        for m in 0..k {
            let (target, push_depth) = pd.handlers[k - 1 - m];
            if push_depth > pd.stack.len() {
                // The byte-compiler keeps the operand stack at or above the
                // protected base inside the extent; anything else is exotic —
                // bail to the interpreter.
                return Err(CompileError::UnsupportedOp("handler-depth"));
            }
            let hit = fb.create_block();
            let next = fb.create_block();
            let is_m = icmp_imm_p(fb, IntCC::Equal, idx, m as i64);
            fb.ins().brif(is_m, hit, &[], next, &[]);
            fb.switch_to_block(hit);
            fb.seal_block(hit);
            let mut boxed: SmallVec<[(ClifValue, ClifValue); 8]> = SmallVec::new();
            for (j, &v) in pd.stack.iter().take(push_depth).enumerate() {
                let v = snapshot_slot_tagged(fb, Some(&rt.refs), &mut boxed, v, pd.reps[j], false);
                fb.def_var(vars[j], v);
            }
            let err = fb
                .ins()
                .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
            fb.def_var(vars[push_depth], err);
            // Release-point revalidation at the landing pad: the match shim
            // (and the unwinding it performed) can run arbitrary Lisp —
            // cleanups, handler-bind hooks, signal hooks — so a leaf with
            // inline dependencies re-establishes them before the handler
            // body runs. The snapshot is exactly the interpreter's landing
            // state: the handler-entry stack + error at the handler target,
            // with the pre-push handler count the CFG's handler edge records
            // (the landed frame and everything above it were popped by the
            // unwind).
            if let Some(epoch) = rt.release_epoch {
                let landed = (0..=push_depth)
                    .map(|j| fb.use_var(vars[j]))
                    .collect::<Vec<_>>();
                let landed_reps = vec![SlotRep::Tagged; landed.len()];
                let handler_len = entry_handlers.get(&target).map_or(0, Vec::len);
                let dsite = deopt_site(fb, target, handler_len, &landed, &landed_reps, deopt_sites);
                emit_release_revalidation(fb, rt, epoch, dsite);
            }
            fb.ins().jump(block_for[&target], &[]);
            fb.switch_to_block(next);
            fb.seal_block(next);
        }
        let se = *signal_exit.get_or_insert_with(|| fb.create_block());
        fb.ins().jump(se, &[]);
    }
    cold.end(fb, None);
    Ok(())
}

/// How baseline model-stack slot `k` holds its value: the lowering keeps one
/// per `stack` slot, in lockstep. Lowering-time only — nothing here reaches
/// runtime metadata (deopt spills stay all-tagged).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotRep {
    /// `stack[k]` is a tagged Lisp `Value`.
    Tagged,
    /// `stack[k]` is an untagged, proven fixnum (cross-op fixnum unboxing).
    RawFixnum,
    /// A float-site result that is not boxed yet (a "flonum"). `stack[k]` is
    /// its TAG WORD: [`UNBOXED_FLOAT_TAG_WORD`] when the value is the float
    /// `f64`, otherwise the tagged fixnum the site's both-fixnum arm
    /// produced. `f64` is ALWAYS the value's double view (for a fixnum, GNU's
    /// `(double) XFIXNUM`). The tag word is never a heap reference: it is
    /// never rooted, stored, returned or passed as a `Value`, and boxing
    /// ([`box_flonum_slot`]) is the only way out.
    ///
    /// `f64` is also the value's IDENTITY: every result is a fresh SSA value
    /// (a new `fadd`, a new merge parameter) and every copy of one result
    /// (`Dup`, `StackRef`, `StackSet`) copies this rep, so two slots with
    /// equal reps are the same Lisp object and must share one box.
    Flonum { f64: ClifValue, kind: FlonumKind },
    /// Normalized I8 NIL/T view, compilation-local. Never a numeric operand,
    /// root, spill or shim argument; observations reconstruct its tagged view.
    Bool,
}

/// What a [`SlotRep::Flonum`] can hold at run time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlonumKind {
    /// Statically a float (an operand was statically a float, so GNU's
    /// contagion makes the result a float on every path): the tag word is
    /// the sentinel on every path, so no run-time test is ever emitted.
    Float,
    /// A float or a fixnum, decided by the tag word at run time: a
    /// `Float`-feedback site whose operands were both fixnums computes a
    /// fixnum (`(+ 2 3)` is 5, not 5.0).
    FloatOrFixnum,
}

/// `TAG_FLOAT` with a null pointer: the tag word of a [`SlotRep::Flonum`]
/// that holds a float. Never a valid `Value` (arena float pointers are
/// non-null). It passes the float tag test `(w & 7) == 7`, so the fused
/// `both_tag_test` classifies a flonum exactly like a boxed float, and fails
/// the fixnum test `(w & 3) == 2`. A word that must never be published:
/// root-window stores, the GC's window seeding and the deopt readback
/// assert it in debug builds.
pub(crate) const UNBOXED_FLOAT_TAG_WORD: i64 = neovm_value::tagged::value::TAG_FLOAT as i64;

impl SlotRep {
    /// [`SlotRep::RawFixnum`] when `raw`, else [`SlotRep::Tagged`].
    #[doc(hidden)]
    pub fn raw_if(raw: bool) -> Self {
        if raw { Self::RawFixnum } else { Self::Tagged }
    }

    /// An unboxed float result (either kind).
    #[doc(hidden)]
    pub fn is_flonum(self) -> bool {
        matches!(self, Self::Flonum { .. })
    }

    /// A flonum that is a float on every path ([`FlonumKind::Float`]).
    #[doc(hidden)]
    pub fn is_static_float(self) -> bool {
        matches!(
            self,
            Self::Flonum {
                kind: FlonumKind::Float,
                ..
            }
        )
    }
}

/// What the flonum lowering did in the function being lowered: the census
/// its tests assert and its `compile` trace event reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct FlonumCensus {
    /// Float-site results left unboxed.
    pub(crate) results: u32,
    /// Boxes made on the ordinary path, where a flonum escapes (one per
    /// result, however many aliases it has).
    pub(crate) escape_boxes: u32,
    /// Boxes made in deopt exits and handler-dispatch blocks.
    pub(crate) cold_boxes: u32,
}

impl FlonumCensus {
    /// Unboxed float-site results (widening-hub observed read; the field
    /// stays pub(crate)).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn results(&self) -> u32 {
        self.results
    }

    /// Ordinary-path escape boxes (widening-hub observed read).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn escape_boxes(&self) -> u32 {
        self.escape_boxes
    }

    /// Deopt/handler-path cold boxes (widening-hub observed read).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn cold_boxes(&self) -> u32 {
        self.cold_boxes
    }
}

thread_local! {
    static FLONUM_CENSUS: std::cell::Cell<FlonumCensus> =
        const { std::cell::Cell::new(FlonumCensus { results: 0, escape_boxes: 0, cold_boxes: 0 }) };
}

/// Start the flonum census for a new function.
pub(crate) fn flonum_census_reset() {
    FLONUM_CENSUS.with(|c| c.set(FlonumCensus::default()));
}

/// The flonum census since the last [`flonum_census_reset`].
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn flonum_census() -> FlonumCensus {
    FLONUM_CENSUS.with(|c| c.get())
}

fn flonum_census_note(update: impl FnOnce(&mut FlonumCensus)) {
    FLONUM_CENSUS.with(|c| {
        let mut census = c.get();
        update(&mut census);
        c.set(census);
    });
}

/// Box one unboxed float result: [`FlonumKind::Float`] is a straight
/// `neovm_jit_make_float` call; [`FlonumKind::FloatOrFixnum`] is the diamond
/// `tag == SENTINEL ? make_float(f64) : tag` (a fixnum result is its own tag
/// word). GNU made exactly one object for the result (`data.c`
/// `float_arith_driver` ends in `make_float`), so this runs once per result.
///
/// `make_float` never reaches a GC safe point, so earlier boxes may wait in
/// registers while this one is made, and it stores nothing in the root
/// window: the `RootWinCarry` record holds on both sides of the diamond.
/// `cold` marks the diamond's blocks cold (a deopt exit).
pub(crate) fn box_flonum_value(
    fb: &mut FunctionBuilder,
    refs: &RtRefs,
    inline: Option<&RtCtx>,
    tag: ClifValue,
    f64: ClifValue,
    kind: FlonumKind,
    cold: bool,
) -> ClifValue {
    // An escape box on the ordinary path bumps the float region inline
    // (`heap_inline::box_f64`); cold exits keep the call.
    let make = |fb: &mut FunctionBuilder| match inline {
        Some(rt) if !cold => super::heap_inline::box_f64(fb, rt, f64),
        _ => {
            let make_float = refs.get(fb.func, Shim::MakeFloat);
            let call = fb.ins().call(make_float, &[f64]);
            fb.inst_results(call)[0]
        }
    };
    match kind {
        FlonumKind::Float => make(fb),
        FlonumKind::FloatOrFixnum => {
            let out = fb.declare_var(types::I64);
            let box_b = fb.create_block();
            let merge = fb.create_block();
            if cold {
                fb.set_cold_block(box_b);
                fb.set_cold_block(merge);
            }
            fb.def_var(out, tag);
            let is_float = icmp_imm_p(fb, IntCC::Equal, tag, UNBOXED_FLOAT_TAG_WORD);
            fb.ins().brif(is_float, box_b, &[], merge, &[]);
            fb.switch_to_block(box_b);
            fb.seal_block(box_b);
            let boxed = make(fb);
            fb.def_var(out, boxed);
            fb.ins().jump(merge, &[]);
            fb.switch_to_block(merge);
            fb.seal_block(merge);
            fb.use_var(out)
        }
    }
}

/// Box flonum slot `k` where it escapes, and rewrite EVERY model-stack alias
/// of it (same rep, see [`SlotRep::Flonum`]) to the box: GNU made one object
/// for this result, all its copies must stay `eq`, and a later escape of an
/// alias must reuse the box. A no-op on a slot that is not a flonum.
///
/// Must run on the op's main line (it dominates the rest of the block),
/// never inside one arm of an op's own branching.
pub(crate) fn box_flonum_slot(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    stack: &mut [ClifValue],
    reps: &mut [SlotRep],
    k: usize,
) -> ClifValue {
    let key = reps[k];
    let SlotRep::Flonum { f64, kind } = key else {
        return stack[k];
    };
    let boxed = box_flonum_value(fb, &rt.refs, Some(rt), stack[k], f64, kind, false);
    for s in 0..stack.len() {
        if reps[s] == key {
            stack[s] = boxed;
            reps[s] = SlotRep::Tagged;
        }
    }
    flonum_census_note(|c| c.escape_boxes += 1);
    boxed
}

/// Force every raw fixnum slot in the model stack back to a tagged `Value`
/// (flonums stay unboxed).
pub(crate) fn retag_raw_fixnums(
    fb: &mut FunctionBuilder,
    stack: &mut [ClifValue],
    reps: &mut [SlotRep],
) {
    for k in 0..stack.len() {
        stack_force_tagged(fb, stack, reps, k);
    }
}

/// Box every flonum in the model stack (alias-shared), leaving raw fixnums
/// raw: the flonum half of [`materialize_model_stack`], for the block edges,
/// which keep a raw fixnum raw when its successor variable is raw.
pub(crate) fn box_all_flonums(
    fb: &mut FunctionBuilder,
    rt: Option<&RtCtx>,
    stack: &mut [ClifValue],
    reps: &mut [SlotRep],
) {
    for k in 0..stack.len() {
        if reps[k].is_flonum() {
            let rt = rt.expect("a flonum implies the runtime refs (float sites declare them)");
            box_flonum_slot(fb, rt, stack, reps, k);
        }
    }
}

/// Force the whole model stack to tagged `Value`s: retag every raw fixnum
/// and box every flonum (alias-shared). Before an op or terminator that
/// roots, snapshots or passes the stack as `Value`s.
pub(crate) fn materialize_model_stack(
    fb: &mut FunctionBuilder,
    rt: Option<&RtCtx>,
    stack: &mut [ClifValue],
    reps: &mut [SlotRep],
) {
    for k in 0..stack.len() {
        match reps[k] {
            SlotRep::Tagged => {}
            SlotRep::Bool => {
                stack[k] = tagged_bool_view(fb, stack[k]);
                reps[k] = SlotRep::Tagged;
            }
            SlotRep::RawFixnum => stack_force_tagged(fb, stack, reps, k),
            SlotRep::Flonum { .. } => {
                let rt = rt.expect("a flonum implies the runtime refs (float sites declare them)");
                box_flonum_slot(fb, rt, stack, reps, k);
            }
        }
    }
}

/// Residual roots for a baseline site: its `Tagged` slots only. A flonum
/// holds no reference (a raw f64 cannot go stale: Lisp floats are
/// immutable), and its tag word must never reach the GC. An empty set
/// resets the root-window record, as [`emit_cond_residual_roots_pre`] does.
pub(crate) fn emit_model_roots_pre(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    stack: &[ClifValue],
    reps: &[SlotRep],
) -> CondRoots {
    let reps = &reps[..stack.len()];
    if !reps
        .iter()
        .any(|rep| rep.is_flonum() || *rep == SlotRep::Bool)
    {
        debug_assert!(
            !reps.contains(&SlotRep::RawFixnum),
            "rooting sites run after the raw retag"
        );
        return emit_cond_residual_roots_pre(fb, rt, stack);
    }
    let tagged: SmallVec<[ClifValue; 16]> = stack
        .iter()
        .zip(reps)
        .filter_map(|(&v, &rep)| match rep {
            SlotRep::Tagged => Some(v),
            // Not a reference either; never reached (the retag runs first).
            SlotRep::RawFixnum => {
                debug_assert!(false, "rooting sites run after the raw retag");
                None
            }
            SlotRep::Bool | SlotRep::Flonum { .. } => None,
        })
        .collect();
    emit_cond_residual_roots_pre(fb, rt, &tagged)
}

/// The tagged value of snapshot slot `slot` in a cold exit (a deopt spill,
/// a handler entry): a raw fixnum is retagged, and a flonum is boxed once
/// per snapshot — `boxed` maps each flonum's `f64` to its box, so aliases
/// share one object (the pattern of the MIR virtual-cons rebuild).
fn snapshot_slot_tagged(
    fb: &mut FunctionBuilder,
    refs: Option<&RtRefs>,
    boxed: &mut SmallVec<[(ClifValue, ClifValue); 8]>,
    v: ClifValue,
    rep: SlotRep,
    cold: bool,
) -> ClifValue {
    match rep {
        SlotRep::Tagged => v,
        SlotRep::Bool => tagged_bool_view(fb, v),
        SlotRep::RawFixnum => retag_fixnum(fb, v),
        SlotRep::Flonum { f64, kind } => {
            if let Some(&(_, b)) = boxed.iter().find(|&&(key, _)| key == f64) {
                return b;
            }
            let refs = refs.expect("a flonum implies the runtime refs (float sites declare them)");
            let b = box_flonum_value(fb, refs, None, v, f64, kind, cold);
            boxed.push((f64, b));
            flonum_census_note(|c| c.cold_boxes += 1);
            b
        }
    }
}

/// Get model-stack slot `k` as a RAW (untagged) fixnum i64 for arithmetic. If the
/// slot is already raw (a prior fixnum arithmetic result in this block), return it
/// directly — the cross-op fast path: no re-guard, no re-untag. Otherwise guard it
/// is a fixnum (deopt else, honoring the cross-block `known` elision) and untag once.
///
/// A flonum is guarded on its tag word, ALWAYS — never elided through `known`
/// or [`is_known_fixnum`] (the 2026-09-14 known-fixnum miscompile): a fixnum
/// tag word is the value, the float sentinel deopts, and the deopt exit boxes
/// the float so the interpreter reruns the op on a real one.
pub(crate) fn stack_as_raw(
    fb: &mut FunctionBuilder,
    deopt: Block,
    stack: &[ClifValue],
    reps: &[SlotRep],
    k: usize,
    known: &HashSet<ClifValue>,
) -> ClifValue {
    match reps[k] {
        SlotRep::RawFixnum => stack[k],
        SlotRep::Bool => {
            // A Lisp Boolean is a symbol, never the numeric integer 0 or 1.
            // Guard the semantic view without consulting fixnum knowledge.
            let tagged = tagged_bool_view(fb, stack[k]);
            let is_fix = fixnum_tag_test(fb, tagged);
            emit_guard(fb, deopt, is_fix);
            sshr_imm_p(fb, tagged, FIXNUM_SHIFT as i64)
        }
        SlotRep::Tagged => {
            guard_fixnum(fb, deopt, stack[k], known);
            sshr_imm_p(fb, stack[k], FIXNUM_SHIFT as i64)
        }
        SlotRep::Flonum { .. } => {
            let is_fix = fixnum_tag_test(fb, stack[k]);
            emit_guard(fb, deopt, is_fix);
            sshr_imm_p(fb, stack[k], FIXNUM_SHIFT as i64)
        }
    }
}

/// Retag model-stack slot `k` to a tagged `Value` if it currently holds a raw
/// fixnum, clearing its raw flag. Used at every boundary where a value escapes the
/// in-flight arithmetic (returns, predicates, car/cdr, calls/gc roots, cross-block
/// edges, deopt/signal snapshots).
pub(crate) fn stack_force_tagged(
    fb: &mut FunctionBuilder,
    stack: &mut [ClifValue],
    reps: &mut [SlotRep],
    k: usize,
) {
    if reps[k] == SlotRep::RawFixnum {
        stack[k] = retag_fixnum(fb, stack[k]);
        reps[k] = SlotRep::Tagged;
    }
}

/// Ops that participate in cross-op fixnum unboxing: they maintain `reps`
/// themselves (arithmetic produces raw results, comparisons consume raw operands,
/// stack shuffles move the raw flags, VarRef tags a separate slow-path snapshot).
/// EVERY OTHER op force-tags the stack first
/// (so its gc_push / signal snapshot / shim args never observe a raw slot) and has
/// its mask re-synced by the caller.
pub(crate) fn op_preserves_raw(op: &Op) -> bool {
    matches!(
        op,
        Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Rem
            | Op::Add1
            | Op::Sub1
            | Op::Negate
            | Op::Max
            | Op::Min
            | Op::Eqlsign
            | Op::Lss
            | Op::Gtr
            | Op::Leq
            | Op::Geq
            | Op::Constant(_)
            | Op::Nil
            | Op::True
            | Op::Pop
            | Op::Dup
            | Op::StackRef(_)
            | Op::StackSet(_)
            | Op::DiscardN(_)
            | Op::VarRef(_)
    )
}

/// An arithmetic or comparison site whose feedback says its fixnum guard
/// fails there (`compile::arith_site_takes_generic`): an inline fixnum fast
/// path whose every miss — a non-fixnum operand, a result out of fixnum range,
/// a zero divisor — calls the interpreter's own builtin through
/// `neovm_jit_arith_generic`, instead of deopting to the interpreter for the
/// rest of the activation.
///
/// * The whole model stack is tagged first: the fallback roots the residual
///   and a signal re-materializes it for a handler, and neither may see a
///   raw fixnum.
/// * The fast path stores no root and runs no nested activation; the
///   fallback roots the residual around its call. The continuation is the
///   meet of the two store histories (`RootWinCarry` rule 2).
/// * The result is TAGGED on both paths (the fallback's may be a bignum or a
///   float), so it is pushed as a tagged value — and the known-fixnum
///   analysis, reading the same predicate, does not call it a fixnum.
#[allow(clippy::too_many_arguments)]
fn lower_generic_arith_site(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    op: &Op,
    stack: &mut Vec<ClifValue>,
    reps: &mut Vec<SlotRep>,
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    signal_exit: &mut Option<Block>,
) -> Result<(), CompileError> {
    let kind = crate::emacs_core::bytecode::ArithGenericKind::from_op(op)
        .ok_or(CompileError::UnsupportedOp("arith-generic"))?;
    let nargs = kind.arity();
    if stack.len() < nargs {
        return Err(CompileError::StackUnderflow);
    }
    materialize_model_stack(fb, Some(rt), stack, reps);
    let at = stack.len() - nargs;
    let operands: Vec<ClifValue> = stack[at..].to_vec();
    stack.truncate(at);
    reps.truncate(at);

    let res_var = fb.declare_var(types::I64);
    let fix_b = fb.create_block();
    let gen_b = fb.create_block();
    let merge = fb.create_block();

    // Fast path: fixnum operands, computed inline.
    let is_fix = if nargs == 2 {
        both_tag_test(
            fb,
            operands[0],
            operands[1],
            FIXNUM_CHECK_MASK as i64,
            FIXNUM_CHECK_VALUE as i64,
        )
    } else {
        fixnum_tag_test(fb, operands[0])
    };
    fb.ins().brif(is_fix, fix_b, &[], gen_b, &[]);
    fb.switch_to_block(fix_b);
    fb.seal_block(fix_b);
    let raw = |fb: &mut FunctionBuilder, v: ClifValue| sshr_imm_p(fb, v, FIXNUM_SHIFT as i64);
    let fast = match op {
        Op::Add | Op::Sub => {
            let (a, b) = (raw(fb, operands[0]), raw(fb, operands[1]));
            let r = raw_fixnum_addsub(fb, gen_b, matches!(op, Op::Sub), a, b);
            retag_fixnum(fb, r)
        }
        Op::Mul => {
            let (a, b) = (raw(fb, operands[0]), raw(fb, operands[1]));
            let r = raw_fixnum_mul(fb, gen_b, a, b);
            retag_fixnum(fb, r)
        }
        Op::Div | Op::Rem => {
            let (a, b) = (raw(fb, operands[0]), raw(fb, operands[1]));
            let r = raw_fixnum_divrem(fb, gen_b, matches!(op, Op::Rem), a, b);
            retag_fixnum(fb, r)
        }
        Op::Max | Op::Min => {
            // Tagging is monotonic, so selecting on the tagged words picks the
            // same operand.
            let cc = if matches!(op, Op::Min) {
                IntCC::SignedLessThan
            } else {
                IntCC::SignedGreaterThan
            };
            let cond = fb.ins().icmp(cc, operands[0], operands[1]);
            fb.ins().select(cond, operands[0], operands[1])
        }
        Op::Eqlsign | Op::Lss | Op::Gtr | Op::Leq | Op::Geq => {
            let cc = match op {
                Op::Eqlsign => IntCC::Equal,
                Op::Lss => IntCC::SignedLessThan,
                Op::Gtr => IntCC::SignedGreaterThan,
                Op::Leq => IntCC::SignedLessThanOrEqual,
                _ => IntCC::SignedGreaterThanOrEqual,
            };
            let cond = fb.ins().icmp(cc, operands[0], operands[1]);
            let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
            let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
            fb.ins().select(cond, t, nil)
        }
        Op::Add1 | Op::Sub1 | Op::Negate => {
            let a = raw(fb, operands[0]);
            let unary = match op {
                Op::Add1 => UnaryKind::Add1,
                Op::Sub1 => UnaryKind::Sub1,
                _ => UnaryKind::Negate,
            };
            let r = raw_fixnum_unop(fb, gen_b, unary, a);
            retag_fixnum(fb, r)
        }
        _ => unreachable!("ArithGenericKind::from_op admitted {op:?}"),
    };
    fb.def_var(res_var, fast);
    fb.ins().jump(merge, &[]);

    // Fallback: every miss above branches here (the tag test, and the range
    // and divisor guards, which target this block instead of a deopt).
    fb.switch_to_block(gen_b);
    fb.seal_block(gen_b);
    let carry_fast = rootwin_carry_snapshot();
    let saved = if stack.is_empty() {
        CondRoots::NONE
    } else {
        emit_cond_residual_roots_pre(fb, rt, stack.as_slice())
    };
    // Operands in registers: `call_args_slot` is sized for the body's
    // CALL sites only, so it must not carry them.
    let vmctx = fb.use_var(rt.vmctx_var);
    // The discriminant is the shim's ABI (`ArithGenericKind` pins it).
    let kind_v = fb.ins().iconst(types::I64, kind as i64);
    let second = if nargs == 2 { operands[1] } else { operands[0] };
    let out_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0);
    let arith_generic = rt.refs.get(fb.func, Shim::ArithGeneric);
    let call = fb.ins().call(
        arith_generic,
        &[vmctx, kind_v, operands[0], second, out_addr],
    );
    let status = fb.inst_results(call)[0];
    emit_cond_residual_roots_post(fb, rt, saved);
    rootwin_carry_meet(&carry_fast);
    let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
    let ok_b = fb.create_block();
    let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
    fb.ins().brif(ok, ok_b, &[], se, &[]);
    fb.switch_to_block(ok_b);
    fb.seal_block(ok_b);
    let slow = fb
        .ins()
        .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
    fb.def_var(res_var, slow);
    fb.ins().jump(merge, &[]);

    fb.switch_to_block(merge);
    fb.seal_block(merge);
    stack.push(fb.use_var(res_var));
    reps.push(SlotRep::Tagged);
    Ok(())
}

/// A `Float`-feedback `+ - * /` site under [`FlonumMode::Off`]: the result
/// is boxed at the site (`neovm_jit_make_float`), as before unboxed floats.
fn lower_float_site_arith_boxed(
    fb: &mut FunctionBuilder,
    rt: &RtCtx,
    op: &Op,
    dsite: Block,
    stack: &mut Vec<ClifValue>,
    reps: &mut Vec<SlotRep>,
) {
    let n = stack.len();
    for k in n - 2..n {
        if reps[k] == SlotRep::Bool {
            // This boxed emitter directly reads I64 operand words in its dead
            // fast arms too. Give it semantic T/NIL, retaining the original
            // Bool snapshot captured before these consumed views were made.
            stack[k] = tagged_bool_view(fb, stack[k]);
            reps[k] = SlotRep::Tagged;
        }
    }
    let res_var = fb.declare_var(types::I64);
    let ff_b = fb.create_block();
    let slow_b = fb.create_block();
    let fix_b = fb.create_block();
    let mix_b = fb.create_block();
    let merge = fb.create_block();
    let both_float = both_float_test(fb, stack, reps, n - 2, n - 1);
    fb.ins().brif(both_float, ff_b, &[], slow_b, &[]);

    // Both floats (the predicted case): unbox and compute.
    fb.switch_to_block(ff_b);
    fb.seal_block(ff_b);
    let fa_val = unbox_float(fb, stack[n - 2]);
    let fb_val = unbox_float(fb, stack[n - 1]);
    let res = emit_float_arith(fb, op, fa_val, fb_val);
    let boxed = box_float(fb, rt, res);
    fb.def_var(res_var, boxed);
    fb.ins().jump(merge, &[]);

    // Not both floats: both fixnums, or a mix, or a non-number.
    fb.switch_to_block(slow_b);
    fb.seal_block(slow_b);
    let both_fix = both_fixnum_test(fb, stack, reps, n - 2, n - 1);
    fb.ins().brif(both_fix, fix_b, &[], mix_b, &[]);

    fb.switch_to_block(fix_b);
    fb.seal_block(fix_b);
    let a = if reps[n - 2] == SlotRep::RawFixnum {
        stack[n - 2]
    } else {
        sshr_imm_p(fb, stack[n - 2], FIXNUM_SHIFT as i64)
    };
    let b = if reps[n - 1] == SlotRep::RawFixnum {
        stack[n - 1]
    } else {
        sshr_imm_p(fb, stack[n - 1], FIXNUM_SHIFT as i64)
    };
    let raw = match op {
        Op::Add | Op::Sub => raw_fixnum_addsub(fb, dsite, matches!(op, Op::Sub), a, b),
        Op::Mul => raw_fixnum_mul(fb, dsite, a, b),
        _ => raw_fixnum_divrem(fb, dsite, false, a, b),
    };
    let tagged = retag_fixnum(fb, raw);
    fb.def_var(res_var, tagged);
    fb.ins().jump(merge, &[]);

    fb.switch_to_block(mix_b);
    fb.seal_block(mix_b);
    let fb_val = stack_as_f64_or_promote(fb, dsite, stack, reps, n - 1);
    let fa_val = stack_as_f64_or_promote(fb, dsite, stack, reps, n - 2);
    let res = emit_float_arith(fb, op, fa_val, fb_val);
    let boxed = box_float(fb, rt, res);
    fb.def_var(res_var, boxed);
    fb.ins().jump(merge, &[]);

    fb.switch_to_block(merge);
    fb.seal_block(merge);
    let out = fb.use_var(res_var);
    stack.truncate(n - 2);
    reps.truncate(n - 2);
    stack.push(out);
    reps.push(SlotRep::Tagged);
}

/// A `Float`-feedback `+ - * /` site whose result stays UNBOXED: a
/// [`SlotRep::Flonum`] the next float op or compare reads directly, boxed
/// only where it escapes ([`box_flonum_slot`] and the snapshot helpers).
///
/// The dispatch is the boxed lowering's — both floats (the predicted case),
/// both fixnums, or a mix, with a non-number deopting — but no arm allocates:
///
/// - both floats and the mix compute an `f64`, and the tag word is the
///   float sentinel;
/// - both fixnums keep GNU's fixnum result (`(+ 2 3)` is 5): the tag word is
///   the tagged fixnum and the `f64` its promotion, so a later float op
///   reads the right double and a later escape boxes nothing;
/// - an operand that is statically a float (GNU contagion) makes the result
///   one on every path: the fixnum arm is not emitted and the result is a
///   [`FlonumKind::Float`], whose tag word no consumer needs to test.
///
/// A flonum operand is read without boxing (its `f64`, or its tag word for
/// the tag tests and the fixnum arm); the deopt snapshot `dsite` boxes it in
/// the cold exit.
pub(crate) fn lower_float_site_arith(
    fb: &mut FunctionBuilder,
    op: &Op,
    dsite: Block,
    stack: &mut Vec<ClifValue>,
    reps: &mut Vec<SlotRep>,
) {
    let n = stack.len();
    let (ia, ib) = (n - 2, n - 1);
    let statically_float = reps[ia].is_static_float() || reps[ib].is_static_float();
    let tag_v = fb.declare_var(types::I64);
    let f_v = fb.declare_var(types::F64);
    let ff_b = fb.create_block();
    let slow_b = fb.create_block();
    let mix_b = fb.create_block();
    let merge = fb.create_block();
    // The float result of the ff and mix arms. The sentinel is a LOCAL
    // `iconst`, never the pooled 7: it feeds the merge's block parameter.
    let def_float = |fb: &mut FunctionBuilder, r: ClifValue| {
        if !statically_float {
            let sentinel = fb.ins().iconst(types::I64, UNBOXED_FLOAT_TAG_WORD);
            fb.def_var(tag_v, sentinel);
        }
        fb.def_var(f_v, r);
        fb.ins().jump(merge, &[]);
    };
    let both_float = both_float_test(fb, stack, reps, ia, ib);
    fb.ins().brif(both_float, ff_b, &[], slow_b, &[]);

    // Both floats (the predicted case): compute.
    fb.switch_to_block(ff_b);
    fb.seal_block(ff_b);
    let fa_val = float_payload(fb, stack, reps, ia);
    let fb_val = float_payload(fb, stack, reps, ib);
    let res = emit_float_arith(fb, op, fa_val, fb_val);
    def_float(fb, res);

    // Not both floats: both fixnums (unless an operand is statically a
    // float), or a mix, or a non-number.
    fb.switch_to_block(slow_b);
    fb.seal_block(slow_b);
    if statically_float {
        fb.ins().jump(mix_b, &[]);
    } else {
        let fix_b = fb.create_block();
        let both_fix = both_fixnum_test(fb, stack, reps, ia, ib);
        fb.ins().brif(both_fix, fix_b, &[], mix_b, &[]);
        fb.switch_to_block(fix_b);
        fb.seal_block(fix_b);
        let a = fixnum_payload(fb, stack, reps, ia);
        let b = fixnum_payload(fb, stack, reps, ib);
        let raw = match op {
            Op::Add | Op::Sub => raw_fixnum_addsub(fb, dsite, matches!(op, Op::Sub), a, b),
            Op::Mul => raw_fixnum_mul(fb, dsite, a, b),
            _ => raw_fixnum_divrem(fb, dsite, false, a, b),
        };
        let tagged = retag_fixnum(fb, raw);
        let promoted = fb.ins().fcvt_from_sint(types::F64, raw);
        fb.def_var(tag_v, tagged);
        fb.def_var(f_v, promoted);
        fb.ins().jump(merge, &[]);
    }

    fb.switch_to_block(mix_b);
    fb.seal_block(mix_b);
    let fb_val = stack_as_f64_or_promote(fb, dsite, stack, reps, ib);
    let fa_val = stack_as_f64_or_promote(fb, dsite, stack, reps, ia);
    let res = emit_float_arith(fb, op, fa_val, fb_val);
    def_float(fb, res);

    fb.switch_to_block(merge);
    fb.seal_block(merge);
    stack.truncate(n - 2);
    reps.truncate(n - 2);
    let f64 = fb.use_var(f_v);
    if statically_float {
        // Never tested (see `FlonumKind::Float`); dead unless a fixnum-only
        // consumer guards it, and then it deopts, as a float must.
        stack.push(fb.ins().iconst(types::I64, UNBOXED_FLOAT_TAG_WORD));
        reps.push(SlotRep::Flonum {
            f64,
            kind: FlonumKind::Float,
        });
    } else {
        stack.push(fb.use_var(tag_v));
        reps.push(SlotRep::Flonum {
            f64,
            kind: FlonumKind::FloatOrFixnum,
        });
    }
    flonum_census_note(|c| c.results += 1);
}

/// Lower one non-control-flow opcode, updating the compile-time operand `stack`
/// (the live CLIF SSA values within the current basic block). Terminators
/// (`Return`/`Goto`/`GotoIf*`) are handled by the block lowerer before this.
#[allow(clippy::too_many_arguments)]
/// How many residual operand-stack slots a call at `pc` leaves dead, when
/// the call is in tail position: an `Op::Call`/`Op::Apply` whose next op is
/// `Return`, with no handler frame active in the function (a signal would
/// dispatch to its block with the whole stack) and not a bit-op intrinsic
/// site (the inline form deopts with the whole stack as its framestate).
/// Nothing after such a call reads the slots below its callee: the return
/// takes the call's result, the frame unbinds on its own, and the callee's
/// arguments are rooted by its backtrace frame. So they need no GC root
/// across the call, which is the whole cost of rooting them (design
/// `p1-1-direct-native-calls` §3.8.4). `None`: not a tail call.
pub(crate) fn tail_call_dead_residuals(
    op: &Op,
    next: Option<&Op>,
    handlers_active: bool,
    spec: Option<SpecCalleeKind>,
    stack_len: usize,
) -> Option<usize> {
    let (Op::Call(n) | Op::Apply(n)) = op else {
        return None;
    };
    if !jit_tail_unrooted_on()
        || next != Some(&Op::Return)
        || handlers_active
        || matches!(spec, Some(SpecCalleeKind::ArithIntrinsic { .. }))
    {
        return None;
    }
    #[cfg(any(test, debug_assertions, feature = "test-support"))]
    TAIL_CALLS_UNROOTED.with(|c| c.set(c.get() + 1));
    stack_len.checked_sub(*n as usize + 1)
}

#[cfg(any(test, debug_assertions, feature = "test-support"))]
thread_local! {
    /// Tail calls lowered without rooting their dead residuals (tests).
    pub(crate) static TAIL_CALLS_UNROOTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn lower_simple_op(
    fb: &mut FunctionBuilder,
    pc: usize,
    deopt_sites: &mut Vec<PendingDeopt>,
    signal_exit: &mut Option<Block>,
    constants: &[Value],
    stack: &mut Vec<ClifValue>,
    // Per-slot representations (cross-op unboxing), kept in lockstep with
    // `stack`.
    reps: &mut Vec<SlotRep>,
    rt: Option<&RtCtx>,
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    // R2 increment B2: an `Op::Call` spec site carries `(sym, expected, slot_ptr,
    // slot_idx, kind)`. `slot_ptr` is the baked `SpecSlot*` (JIT); `slot_idx` indexes
    // the AOT sidecar's `spec_slot_base`/`spec_expected_base` arrays.
    spec: Option<(u32, u64, i64, usize, SpecCalleeKind)>,
    op: &Op,
    // Cross-block known-fixnum operand values at this block (seeded by
    // `lower_leaf_full` from `compute_known_fixnum_slots`); `guard_fixnum` elides
    // guards for members.
    known: &HashSet<ClifValue>,
    // R1a: heap-constant reloc vector base (baked in entry) + bits->index map, so
    // `Op::Constant` loads a heap object from reloc_base[idx] instead of baking it.
    reloc_base: Option<ClifValue>,
    reloc_index: &std::collections::HashMap<usize, u32>,
    // R2 increment B2: false → JIT (spec `expected`/`slot` baked as `iconst`,
    // byte-identical); true → AOT (loaded from the sidecar's `spec_expected_base`/
    // `spec_slot_base` at `slot_idx`). The two bases are `Some` only in AOT mode at a
    // body with an `Op::Call` spec site (loaded once in the entry block).
    aot: bool,
    spec_slot_base: Option<ClifValue>,
    spec_expected_base: Option<ClifValue>,
    // `make-closure` patched prefix + the callee constant base bound in the entry
    // block (JIT only, `None` when the prefix is 0): `Op::Constant(idx)` with
    // `idx < dynamic_prefix` loads `consts_base[idx]` instead of baking.
    dynamic_prefix: usize,
    consts_base: Option<ClifValue>,
) -> Result<(), CompileError> {
    lower_simple_op_with_store_proof(
        fb,
        pc,
        deopt_sites,
        signal_exit,
        constants,
        stack,
        reps,
        rt,
        handlers,
        pending,
        spec,
        op,
        known,
        reloc_base,
        reloc_index,
        aot,
        spec_slot_base,
        spec_expected_base,
        dynamic_prefix,
        consts_base,
        super::heap_inline::StoreProof::default(),
    )
}

/// Shared per-op lowering with explicit proofs for a store's operands.
/// Baseline callers use [`lower_simple_op`] and retain their dynamic tests.
/// A proof never replaces the caller's explicit guard or the barrier's owner
/// window; a stored-value proof only filters GEN1's remembered-set test.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_simple_op_with_store_proof(
    fb: &mut FunctionBuilder,
    pc: usize,
    deopt_sites: &mut Vec<PendingDeopt>,
    signal_exit: &mut Option<Block>,
    constants: &[Value],
    stack: &mut Vec<ClifValue>,
    // Per-slot representations (cross-op unboxing), kept in lockstep with
    // `stack`.
    reps: &mut Vec<SlotRep>,
    rt: Option<&RtCtx>,
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    // R2 increment B2: an `Op::Call` spec site carries `(sym, expected, slot_ptr,
    // slot_idx, kind)`. `slot_ptr` is the baked `SpecSlot*` (JIT); `slot_idx` indexes
    // the AOT sidecar's `spec_slot_base`/`spec_expected_base` arrays.
    spec: Option<(u32, u64, i64, usize, SpecCalleeKind)>,
    op: &Op,
    // Cross-block known-fixnum operand values at this block (seeded by
    // `lower_leaf_full` from `compute_known_fixnum_slots`); `guard_fixnum` elides
    // guards for members.
    known: &HashSet<ClifValue>,
    // R1a: heap-constant reloc vector base (baked in entry) + bits->index map, so
    // `Op::Constant` loads a heap object from reloc_base[idx] instead of baking it.
    reloc_base: Option<ClifValue>,
    reloc_index: &std::collections::HashMap<usize, u32>,
    // R2 increment B2: false → JIT (spec `expected`/`slot` baked as `iconst`,
    // byte-identical); true → AOT (loaded from the sidecar's `spec_expected_base`/
    // `spec_slot_base` at `slot_idx`). The two bases are `Some` only in AOT mode at a
    // body with an `Op::Call` spec site (loaded once in the entry block).
    aot: bool,
    spec_slot_base: Option<ClifValue>,
    spec_expected_base: Option<ClifValue>,
    // `make-closure` patched prefix + the callee constant base bound in the entry
    // block (JIT only, `None` when the prefix is 0): `Op::Constant(idx)` with
    // `idx < dynamic_prefix` loads `consts_base[idx]` instead of baking.
    dynamic_prefix: usize,
    consts_base: Option<ClifValue>,
    store_proof: super::heap_inline::StoreProof,
) -> Result<(), CompileError> {
    // Non-unboxing ops must see only tagged Values: force-tag the whole stack so
    // their gc_push / signal snapshot / shim args never observe a raw slot (closes
    // the GC-root + dispatch-snapshot soundness holes in one place). A
    // resident flonum below an audited op's operands is the one exception:
    // every reader of those slots is representation-aware.
    let residual = if op_preserves_raw(op) {
        None
    } else {
        Some(prepare_op_operands(fb, rt, op, stack, reps)?)
    };
    #[cfg(debug_assertions)]
    let residual_before: Option<Vec<ClifValue>> = residual.map(|keep| stack[..keep].to_vec());
    lower_simple_op_arms(
        fb,
        pc,
        deopt_sites,
        signal_exit,
        constants,
        stack,
        reps,
        rt,
        handlers,
        pending,
        spec,
        op,
        known,
        reloc_base,
        reloc_index,
        aot,
        spec_slot_base,
        spec_expected_base,
        dynamic_prefix,
        consts_base,
        store_proof,
    )?;
    // Re-sync the reps after a non-unboxing op: the slots below `keep` are
    // untouched (the audited-op invariant, checked in debug builds), and its
    // result is tagged. Unboxing ops keep `reps` in lockstep themselves.
    if let Some(keep) = residual {
        #[cfg(debug_assertions)]
        debug_assert!(
            residual_before.as_deref() == stack.get(..keep),
            "{op:?} rewrote the model stack below its operands"
        );
        reps.truncate(keep);
        reps.resize(stack.len(), SlotRep::Tagged);
    }
    debug_assert_eq!(stack.len(), reps.len(), "{op:?} left reps desynced");
    Ok(())
}

/// Ops whose lowering reads nothing below its operands except through
/// [`deopt_site`], [`signal_target_for_site`] and [`emit_model_roots_pre`] —
/// all representation-aware — so under [`FlonumMode::Resident`] a flonum
/// below its operands stays unboxed across it (an audited list: an op that
/// reads a deeper slot any other way must not be here; the resync's debug
/// check catches one that rewrites them).
pub(crate) fn op_keeps_residual_flonums(op: &Op) -> bool {
    matches!(
        op,
        Op::Call(_)
            | Op::Apply(_)
            | Op::Aset
            | Op::CallBuiltin(..)
            | Op::CallBuiltinSym(..)
            | Op::List(_)
            | Op::Cons
            | Op::Car
            | Op::Cdr
            | Op::CarSafe
            | Op::CdrSafe
            | Op::Eq
            | Op::Null
            | Op::Not
            | Op::Consp
            | Op::Stringp
            | Op::Listp
            | Op::Symbolp
            | Op::Integerp
            | Op::Numberp
            | Op::VarSet(_)
    ) || direct_builtin_spec(op).is_some()
        || slice_builtin_spec(op).is_some()
}

/// Before a non-unboxing op: tag what it may observe, and return `keep`, the
/// depth below which its lowering leaves the model stack untouched. Raw
/// fixnums are always retagged. Under [`FlonumMode::Resident`] an audited op
/// ([`op_keeps_residual_flonums`]) boxes only its own operands (and their
/// aliases, which then share the box); every other op boxes every flonum.
pub(crate) fn prepare_op_operands(
    fb: &mut FunctionBuilder,
    rt: Option<&RtCtx>,
    op: &Op,
    stack: &mut [ClifValue],
    reps: &mut [SlotRep],
) -> Result<usize, CompileError> {
    if reps.contains(&SlotRep::Bool) {
        let (needs, _) = super::simple_effect(op)?;
        let at = stack
            .len()
            .checked_sub(needs)
            .ok_or(CompileError::StackUnderflow)?;
        let resident = super::jit_flonum_mode() == super::FlonumMode::Resident
            && op_keeps_residual_flonums(op);
        // Preserve the old float alias policy. Boolean views are per consumed
        // slot and never rewrite an untouched residual flag or its aliases.
        for k in 0..stack.len() {
            match reps[k] {
                SlotRep::RawFixnum => stack_force_tagged(fb, stack, reps, k),
                SlotRep::Bool if k >= at => {
                    stack[k] = tagged_bool_view(fb, stack[k]);
                    reps[k] = SlotRep::Tagged;
                }
                SlotRep::Flonum { .. } if !resident || k >= at => {
                    let rt =
                        rt.expect("a flonum implies the runtime refs (float sites declare them)");
                    box_flonum_slot(fb, rt, stack, reps, k);
                }
                SlotRep::Tagged | SlotRep::Bool | SlotRep::Flonum { .. } => {}
            }
        }
        return Ok(at);
    }
    if super::jit_flonum_mode() == super::FlonumMode::Resident
        && op_keeps_residual_flonums(op)
        && let Ok((needs, _)) = super::simple_effect(op)
    {
        let at = stack
            .len()
            .checked_sub(needs)
            .ok_or(CompileError::StackUnderflow)?;
        retag_raw_fixnums(fb, stack, reps);
        for k in at..stack.len() {
            if reps[k].is_flonum() {
                let rt = rt.expect("a flonum implies the runtime refs (float sites declare them)");
                box_flonum_slot(fb, rt, stack, reps, k);
            }
        }
        return Ok(at);
    }
    materialize_model_stack(fb, rt, stack, reps);
    // Everything is tagged now, so the resync owes nothing to the residual.
    Ok(0)
}

/// The per-op arms of [`lower_simple_op`], after its operand preparation.
#[allow(clippy::too_many_arguments)]
fn lower_simple_op_arms(
    fb: &mut FunctionBuilder,
    pc: usize,
    deopt_sites: &mut Vec<PendingDeopt>,
    signal_exit: &mut Option<Block>,
    constants: &[Value],
    stack: &mut Vec<ClifValue>,
    // Per-slot representations (cross-op unboxing), kept in lockstep with
    // `stack`.
    reps: &mut Vec<SlotRep>,
    rt: Option<&RtCtx>,
    handlers: &[HandlerStatic],
    pending: &mut Vec<PendingDispatch>,
    // R2 increment B2: an `Op::Call` spec site carries `(sym, expected, slot_ptr,
    // slot_idx, kind)`. `slot_ptr` is the baked `SpecSlot*` (JIT); `slot_idx` indexes
    // the AOT sidecar's `spec_slot_base`/`spec_expected_base` arrays.
    spec: Option<(u32, u64, i64, usize, SpecCalleeKind)>,
    op: &Op,
    // Cross-block known-fixnum operand values at this block (seeded by
    // `lower_leaf_full` from `compute_known_fixnum_slots`); `guard_fixnum` elides
    // guards for members.
    known: &HashSet<ClifValue>,
    // R1a: heap-constant reloc vector base (baked in entry) + bits->index map, so
    // `Op::Constant` loads a heap object from reloc_base[idx] instead of baking it.
    reloc_base: Option<ClifValue>,
    reloc_index: &std::collections::HashMap<usize, u32>,
    // R2 increment B2: false → JIT (spec `expected`/`slot` baked as `iconst`,
    // byte-identical); true → AOT (loaded from the sidecar's `spec_expected_base`/
    // `spec_slot_base` at `slot_idx`). The two bases are `Some` only in AOT mode at a
    // body with an `Op::Call` spec site (loaded once in the entry block).
    aot: bool,
    spec_slot_base: Option<ClifValue>,
    spec_expected_base: Option<ClifValue>,
    // `make-closure` patched prefix + the callee constant base bound in the entry
    // block (JIT only, `None` when the prefix is 0): `Op::Constant(idx)` with
    // `idx < dynamic_prefix` loads `consts_base[idx]` instead of baking.
    dynamic_prefix: usize,
    consts_base: Option<ClifValue>,
    store_proof: super::heap_inline::StoreProof,
) -> Result<(), CompileError> {
    if let Some(rt) = rt
        && !aot
        && super::arith_site_takes_generic(op, pc)
    {
        return lower_generic_arith_site(fb, rt, op, stack, reps, handlers, pending, signal_exit);
    }
    match op {
        // A `make-closure`-patched slot: per-instance, so load it through the
        // executing callee's constant vector (live, exactly the interpreter's
        // read) instead of baking the compile-time instance's value.
        Op::Constant(idx) if (*idx as usize) < dynamic_prefix => {
            let base = consts_base.expect("consts_base bound for a dynamic-prefix leaf");
            let off = i32::try_from(*idx as usize * 8).map_err(|_| CompileError::BadOperand)?;
            let cv = fb
                .ins()
                .load(types::I64, MemFlagsData::trusted(), base, off);
            stack.push(cv);
            reps.push(SlotRep::Tagged);
        }
        Op::Constant(idx) => {
            let v = constants
                .get(*idx as usize)
                .ok_or(CompileError::BadOperand)?;
            // Reloc-load when this const's bits are in the per-leaf reloc vector,
            // else bake. Keyed on `reloc_index` PRESENCE (not `is_heap_object`):
            //  - heap objects are ALWAYS collected (both JIT + AOT) → present → load
            //    (never bake a heap pointer; GC-pointer-free + AOT-portable, R1a);
            //  - a non-nil/t SYMBOL const is collected ONLY under AOT
            //    (collect_baseline_aot_relocs, const_relocs_for_aot) → present under
            //    AOT → loads its session-stable reloc; absent under JIT → bakes. This
            //    closes the audit CRITICAL #1: a quoted/arg symbol const took the
            //    iconst else-branch and baked its SESSION SymId (silent cross-session
            //    corruption). JIT stays byte-identical (its reloc_index never holds an
            //    op-symbol), exactly as the CallBuiltinSym site below.
            let cv = if reloc_index.contains_key(&v.bits()) {
                let i = reloc_index[&v.bits()];
                let base = reloc_base.expect("reloc_base set when a const is reloc'd");
                fb.ins()
                    .load(types::I64, MemFlagsData::trusted(), base, (i * 8) as i32)
            } else {
                // Fixnum / nil / t / char (immediate, session-stable): bake the bits.
                fb.ins().iconst(types::I64, v.bits() as i64)
            };
            stack.push(cv);
            reps.push(SlotRep::Tagged);
        }
        Op::Nil => {
            stack.push(fb.ins().iconst(types::I64, Value::NIL.bits() as i64));
            reps.push(SlotRep::Tagged);
        }
        Op::True => {
            stack.push(fb.ins().iconst(types::I64, Value::T.bits() as i64));
            reps.push(SlotRep::Tagged);
        }
        Op::Pop => {
            stack.pop().ok_or(CompileError::StackUnderflow)?;
            reps.pop();
        }
        Op::Dup => {
            let top = *stack.last().ok_or(CompileError::StackUnderflow)?;
            let top_raw = *reps.last().ok_or(CompileError::StackUnderflow)?;
            stack.push(top);
            reps.push(top_raw);
        }
        Op::StackRef(n) => {
            // 0 = top of stack, 1 = one below, ...
            let n = *n as usize;
            let idx = stack
                .len()
                .checked_sub(1 + n)
                .ok_or(CompileError::StackUnderflow)?;
            stack.push(stack[idx]);
            reps.push(reps[idx]);
        }
        Op::StackSet(n) => {
            // Assign TOS into the slot N below TOS, then pop TOS (N = 0 == pop).
            let n = *n as usize;
            let top = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let top_raw = reps.pop().ok_or(CompileError::StackUnderflow)?;
            if n != 0 {
                let idx = stack
                    .len()
                    .checked_sub(n)
                    .ok_or(CompileError::StackUnderflow)?;
                stack[idx] = top;
                reps[idx] = top_raw;
            }
        }
        Op::DiscardN(raw) => {
            // Low 7 bits: count to discard. High bit: keep TOS in the last kept
            // slot before discarding. Pure operand-stack manipulation.
            let preserve_tos = (*raw & 0x80) != 0;
            let n = (*raw & 0x7F) as usize;
            if n != 0 {
                let len = stack.len();
                if preserve_tos {
                    let target = len.checked_sub(1 + n).ok_or(CompileError::StackUnderflow)?;
                    stack[target] = stack[len - 1];
                    reps[target] = reps[len - 1];
                } else if n > len {
                    return Err(CompileError::StackUnderflow);
                }
                stack.truncate(len - n);
                reps.truncate(len - n);
            }
        }
        Op::Add | Op::Sub | Op::Mul | Op::Div => {
            let n = stack.len();
            if n < 2 {
                return Err(CompileError::StackUnderflow);
            }
            let dsite = deopt_site(fb, pc, handlers.len(), stack, reps, deopt_sites);
            // FLOAT SITE: the interpreter has seen floats here, so predict
            // floats — ONE combined tag test and branch, then unbox and
            // compute; that is no more than the old float-only arm paid, and
            // `nbody` (26 such sites in one body) is the benchmark that
            // measures it. But feedback is sticky from one float pair and the
            // fixnum fast arm records nothing, so the site may be fixnum-hot:
            // on the not-both-floats path dispatch again — both fixnums -> the
            // fixnum arm (GNU: fixnum op fixnum is a FIXNUM, `(+ 2 3)` is 5
            // not 5.0); one of each -> promote the fixnum and compute in f64;
            // a non-number -> deopt. Both PROVEN fixnums skip all of it.
            if let Some(rt) = rt
                && matches!(
                    super::active_numeric_feedback(pc),
                    crate::emacs_core::jit::NumericFeedback::Float
                )
                && !(reps[n - 1] == SlotRep::RawFixnum && reps[n - 2] == SlotRep::RawFixnum)
            {
                if !aot && super::jit_flonum_mode() != super::FlonumMode::Off {
                    lower_float_site_arith(fb, op, dsite, stack, reps);
                } else {
                    lower_float_site_arith_boxed(fb, rt, op, dsite, stack, reps);
                }
                return Ok(());
            }
            let b = stack_as_raw(fb, dsite, stack, reps, n - 1, known);
            let a = stack_as_raw(fb, dsite, stack, reps, n - 2, known);
            stack.truncate(n - 2);
            reps.truncate(n - 2);
            let res = match op {
                Op::Add | Op::Sub => raw_fixnum_addsub(fb, dsite, matches!(op, Op::Sub), a, b),
                Op::Mul => raw_fixnum_mul(fb, dsite, a, b),
                _ => raw_fixnum_divrem(fb, dsite, false, a, b),
            };
            stack.push(res);
            reps.push(SlotRep::RawFixnum);
        }
        Op::Rem => {
            let n = stack.len();
            if n < 2 {
                return Err(CompileError::StackUnderflow);
            }
            let dsite = deopt_site(fb, pc, handlers.len(), stack, reps, deopt_sites);
            let b = stack_as_raw(fb, dsite, stack, reps, n - 1, known);
            let a = stack_as_raw(fb, dsite, stack, reps, n - 2, known);
            stack.truncate(n - 2);
            reps.truncate(n - 2);
            stack.push(raw_fixnum_divrem(fb, dsite, true, a, b));
            reps.push(SlotRep::RawFixnum);
        }
        Op::Eq => {
            // Bit-equal -> t natively. Differing bits can still be `eq` only
            // through a symbol-with-pos (GNU `slow_eq` unwraps nothing
            // else), and a symbol-with-pos is a veclike: when neither
            // operand carries the veclike tag the answer is nil right here.
            // Only a veclike operand reaches the read-only slow-path shim
            // (cold), which tests `symbols-with-pos-enabled`.
            // `NEOVM_JIT_EQ_PREFILTER=off` emits the former shape (every
            // mismatch calls the shim) for a single-build A/B.
            let rt = rt.ok_or(CompileError::UnsupportedOp("eq"))?;
            let b = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let a = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let res = fb.declare_var(types::I64);
            let fast = fb.create_block();
            let slow = fb.create_block();
            let merge = fb.create_block();
            let check = super::jit_eq_prefilter_on().then(|| fb.create_block());
            let same = fb.ins().icmp(IntCC::Equal, a, b);
            fb.ins().brif(same, fast, &[], check.unwrap_or(slow), &[]);

            fb.switch_to_block(fast);
            fb.seal_block(fast);
            let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
            fb.def_var(res, t);
            fb.ins().jump(merge, &[]);

            if let Some(check) = check {
                fb.switch_to_block(check);
                fb.seal_block(check);
                let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                fb.def_var(res, nil);
                let a_veclike = has_veclike_tag(fb, a);
                let b_veclike = has_veclike_tag(fb, b);
                let either_veclike = fb.ins().bor(a_veclike, b_veclike);
                fb.ins().brif(either_veclike, slow, &[], merge, &[]);
            }

            fb.switch_to_block(slow);
            fb.seal_block(slow);
            if check.is_some() {
                fb.set_cold_block(slow);
            }
            let vmctx = fb.use_var(rt.vmctx_var);
            let eq_slow = rt.refs.get(fb.func, Shim::EqSlow);
            let call = fb.ins().call(eq_slow, &[vmctx, a, b]);
            let slow_res = fb.inst_results(call)[0];
            fb.def_var(res, slow_res);
            fb.ins().jump(merge, &[]);

            fb.switch_to_block(merge);
            fb.seal_block(merge);
            stack.push(fb.use_var(res));
        }
        Op::Symbolp => {
            // Symbol tag -> t natively (nil/t are symbols). A value with any
            // other tag but veclike is nil natively; a veclike reaches the
            // read-only slow-path shim (cold), which answers t only for a
            // symbol-with-pos while `symbols-with-pos-enabled`.
            // `NEOVM_JIT_EQ_PREFILTER=off`: every non-symbol calls the shim.
            let rt = rt.ok_or(CompileError::UnsupportedOp("symbolp"))?;
            let a = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let res = fb.declare_var(types::I64);
            let fast = fb.create_block();
            let slow = fb.create_block();
            let merge = fb.create_block();
            let check = super::jit_eq_prefilter_on().then(|| fb.create_block());
            let tag = band_imm_p(fb, a, TAG_MASK as i64);
            let is_sym = icmp_imm_p(fb, IntCC::Equal, tag, TAG_SYMBOL as i64);
            fb.ins().brif(is_sym, fast, &[], check.unwrap_or(slow), &[]);

            fb.switch_to_block(fast);
            fb.seal_block(fast);
            let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
            fb.def_var(res, t);
            fb.ins().jump(merge, &[]);

            if let Some(check) = check {
                fb.switch_to_block(check);
                fb.seal_block(check);
                let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                fb.def_var(res, nil);
                let is_veclike = icmp_imm_p(
                    fb,
                    IntCC::Equal,
                    tag,
                    neovm_value::tagged::value::TAG_VECLIKE as i64,
                );
                fb.ins().brif(is_veclike, slow, &[], merge, &[]);
            }

            fb.switch_to_block(slow);
            fb.seal_block(slow);
            if check.is_some() {
                fb.set_cold_block(slow);
            }
            let vmctx = fb.use_var(rt.vmctx_var);
            let symbolp_slow = rt.refs.get(fb.func, Shim::SymbolpSlow);
            let call = fb.ins().call(symbolp_slow, &[vmctx, a]);
            let slow_res = fb.inst_results(call)[0];
            fb.def_var(res, slow_res);
            fb.ins().jump(merge, &[]);

            fb.switch_to_block(merge);
            fb.seal_block(merge);
            stack.push(fb.use_var(res));
        }
        Op::Add1 | Op::Sub1 | Op::Negate => {
            let n = stack.len();
            if n < 1 {
                return Err(CompileError::StackUnderflow);
            }
            let dsite = deopt_site(fb, pc, handlers.len(), stack, reps, deopt_sites);
            let a = stack_as_raw(fb, dsite, stack, reps, n - 1, known);
            stack.truncate(n - 1);
            reps.truncate(n - 1);
            let kind = match op {
                Op::Add1 => UnaryKind::Add1,
                Op::Sub1 => UnaryKind::Sub1,
                Op::Negate => UnaryKind::Negate,
                _ => unreachable!("matched Add1/Sub1/Negate above"),
            };
            stack.push(raw_fixnum_unop(fb, dsite, kind, a));
            reps.push(SlotRep::RawFixnum);
        }
        Op::Eqlsign | Op::Lss | Op::Gtr | Op::Leq | Op::Geq => {
            let n = stack.len();
            if n < 2 {
                return Err(CompileError::StackUnderflow);
            }
            let dsite = deopt_site(fb, pc, handlers.len(), stack, reps, deopt_sites);
            // FLOAT SITE — same float-first dispatch as the arithmetic ops.
            // Both floats: a plain IEEE `fcmp` (ordered: every relation is
            // false against NaN, as the builtins are). Both fixnums: integer
            // compare. One of each: GNU `arithcompare` — promote, and if the
            // doubles TIE re-decide on the exact integers, because a fixnum
            // above 2^53 rounds when promoted. Result is t/nil either way.
            // Flonum operands are read unboxed (their `f64`, and their tag
            // word for the tag tests and the fixnum arm); a statically-float
            // one leaves no fixnum arm.
            if matches!(
                super::active_numeric_feedback(pc),
                crate::emacs_core::jit::NumericFeedback::Float
            ) && !(reps[n - 1] == SlotRep::RawFixnum && reps[n - 2] == SlotRep::RawFixnum)
            {
                let statically_float =
                    reps[n - 2].is_static_float() || reps[n - 1].is_static_float();
                let res_var = fb.declare_var(types::I64);
                let ff_b = fb.create_block();
                let slow_b = fb.create_block();
                let fix_b = (!statically_float).then(|| fb.create_block());
                let mix_b = fb.create_block();
                let merge = fb.create_block();
                let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
                let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
                let cc = match op {
                    Op::Eqlsign => IntCC::Equal,
                    Op::Lss => IntCC::SignedLessThan,
                    Op::Gtr => IntCC::SignedGreaterThan,
                    Op::Leq => IntCC::SignedLessThanOrEqual,
                    _ => IntCC::SignedGreaterThanOrEqual,
                };
                let fcc: cranelift_codegen::ir::condcodes::FloatCC = match op {
                    Op::Eqlsign => cranelift_codegen::ir::condcodes::FloatCC::Equal,
                    Op::Lss => cranelift_codegen::ir::condcodes::FloatCC::LessThan,
                    Op::Gtr => cranelift_codegen::ir::condcodes::FloatCC::GreaterThan,
                    Op::Leq => cranelift_codegen::ir::condcodes::FloatCC::LessThanOrEqual,
                    _ => cranelift_codegen::ir::condcodes::FloatCC::GreaterThanOrEqual,
                };
                let both_float = both_float_test(fb, stack, reps, n - 2, n - 1);
                fb.ins().brif(both_float, ff_b, &[], slow_b, &[]);

                fb.switch_to_block(ff_b);
                fb.seal_block(ff_b);
                let fa_val = float_payload(fb, stack, reps, n - 2);
                let fb_val = float_payload(fb, stack, reps, n - 1);
                let cond = fb.ins().fcmp(fcc, fa_val, fb_val);
                let r = fb.ins().select(cond, t, nil);
                fb.def_var(res_var, r);
                fb.ins().jump(merge, &[]);

                fb.switch_to_block(slow_b);
                fb.seal_block(slow_b);
                if let Some(fix_b) = fix_b {
                    let both_fix = both_fixnum_test(fb, stack, reps, n - 2, n - 1);
                    fb.ins().brif(both_fix, fix_b, &[], mix_b, &[]);

                    fb.switch_to_block(fix_b);
                    fb.seal_block(fix_b);
                    let a = fixnum_payload(fb, stack, reps, n - 2);
                    let b = fixnum_payload(fb, stack, reps, n - 1);
                    let cond = fb.ins().icmp(cc, a, b);
                    let r = fb.ins().select(cond, t, nil);
                    fb.def_var(res_var, r);
                    fb.ins().jump(merge, &[]);
                } else {
                    fb.ins().jump(mix_b, &[]);
                }

                fb.switch_to_block(mix_b);
                fb.seal_block(mix_b);
                let (fb_val, ib) = stack_as_f64_and_int(fb, dsite, stack, reps, n - 1);
                let (fa_val, ia) = stack_as_f64_and_int(fb, dsite, stack, reps, n - 2);
                let cf = fb.ins().fcmp(fcc, fa_val, fb_val);
                let tie = fb.ins().fcmp(
                    cranelift_codegen::ir::condcodes::FloatCC::Equal,
                    fa_val,
                    fb_val,
                );
                let ci = fb.ins().icmp(cc, ia, ib);
                let cond = fb.ins().select(tie, ci, cf);
                let r = fb.ins().select(cond, t, nil);
                fb.def_var(res_var, r);
                fb.ins().jump(merge, &[]);

                fb.switch_to_block(merge);
                fb.seal_block(merge);
                let out = fb.use_var(res_var);
                stack.truncate(n - 2);
                reps.truncate(n - 2);
                stack.push(out);
                reps.push(SlotRep::Tagged);
                return Ok(());
            }
            let (a, b) = if reps[n - 2] == SlotRep::Tagged && reps[n - 1] == SlotRep::Tagged {
                // Fixnum tagging (4*x + 2) preserves signed integer order.
                // Keep tagged operands when neither came from raw arithmetic;
                // otherwise retain the existing cross-op unboxed path.
                let (a, b) = (stack[n - 2], stack[n - 1]);
                guard_fixnum(fb, dsite, b, known);
                guard_fixnum(fb, dsite, a, known);
                (a, b)
            } else {
                let b = stack_as_raw(fb, dsite, stack, reps, n - 1, known);
                let a = stack_as_raw(fb, dsite, stack, reps, n - 2, known);
                (a, b)
            };
            stack.truncate(n - 2);
            reps.truncate(n - 2);
            let cc = match op {
                Op::Eqlsign => IntCC::Equal,
                Op::Lss => IntCC::SignedLessThan,
                Op::Gtr => IntCC::SignedGreaterThan,
                Op::Leq => IntCC::SignedLessThanOrEqual,
                Op::Geq => IntCC::SignedGreaterThanOrEqual,
                _ => unreachable!("matched comparison ops above"),
            };
            // Operands share a representation; the result is tagged t/nil.
            let cond = fb.ins().icmp(cc, a, b);
            let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
            let nil = fb.ins().iconst(types::I64, Value::NIL.bits() as i64);
            stack.push(fb.ins().select(cond, t, nil));
            reps.push(SlotRep::Tagged);
        }
        Op::Null | Op::Not | Op::Consp | Op::Stringp | Op::Listp => {
            let a = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let kind = match op {
                Op::Null | Op::Not => PredKind::Null,
                Op::Consp => PredKind::Consp,
                Op::Stringp => PredKind::Stringp,
                Op::Listp => PredKind::Listp,
                _ => unreachable!("matched predicate ops above"),
            };
            stack.push(lower_predicate(fb, kind, a));
        }
        Op::Car | Op::Cdr => {
            // Non-raw: the top-of-fn materialization tagged the stack; the
            // deopt snapshot's mask is all-false (cold retag is a no-op here).
            let dsite = deopt_site(fb, pc, handlers.len(), stack, reps, deopt_sites);
            let a = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let is_cdr = matches!(op, Op::Cdr);
            stack.push(lower_car_cdr(fb, Some(dsite), is_cdr, false, a));
        }
        Op::CarSafe | Op::CdrSafe => {
            let a = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let is_cdr = matches!(op, Op::CdrSafe);
            stack.push(lower_car_cdr(fb, None, is_cdr, true, a));
        }
        Op::Max | Op::Min => {
            // Both fixnum -> select the larger/smaller RAW operand (one of the two
            // valid raw inputs, so the result stays raw); otherwise deopt to the
            // interpreter's number-coercing builtin.
            let n = stack.len();
            if n < 2 {
                return Err(CompileError::StackUnderflow);
            }
            let dsite = deopt_site(fb, pc, handlers.len(), stack, reps, deopt_sites);
            let b = stack_as_raw(fb, dsite, stack, reps, n - 1, known);
            let a = stack_as_raw(fb, dsite, stack, reps, n - 2, known);
            stack.truncate(n - 2);
            reps.truncate(n - 2);
            stack.push(raw_fixnum_maxmin(fb, matches!(op, Op::Min), a, b));
            reps.push(SlotRep::RawFixnum);
        }
        Op::Integerp | Op::Numberp => {
            // Fixnum tag -> t natively; anything else (bignum/float/non-number)
            // through the context-free slow shim.
            let rt = rt.ok_or(CompileError::UnsupportedOp("predicate"))?;
            let a = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let shim = rt.refs.get(
                fb.func,
                if matches!(op, Op::Integerp) {
                    Shim::IntegerpSlow
                } else {
                    Shim::NumberpSlow
                },
            );
            let res = fb.declare_var(types::I64);
            let fast = fb.create_block();
            let slow = fb.create_block();
            let merge = fb.create_block();
            let tagbits = band_imm_p(fb, a, FIXNUM_CHECK_MASK as i64);
            let is_fix = fb
                .ins()
                .icmp_imm_u(IntCC::Equal, tagbits, FIXNUM_CHECK_VALUE as i64);
            fb.ins().brif(is_fix, fast, &[], slow, &[]);

            fb.switch_to_block(fast);
            fb.seal_block(fast);
            let t = fb.ins().iconst(types::I64, Value::T.bits() as i64);
            fb.def_var(res, t);
            fb.ins().jump(merge, &[]);

            fb.switch_to_block(slow);
            fb.seal_block(slow);
            let call = fb.ins().call(shim, &[a]);
            let slow_res = fb.inst_results(call)[0];
            fb.def_var(res, slow_res);
            fb.ins().jump(merge, &[]);

            fb.switch_to_block(merge);
            fb.seal_block(merge);
            stack.push(fb.use_var(res));
        }
        Op::VarRef(idx) => {
            // Read through the runtime's variable machinery (buffer-locals,
            // redirects); can signal void-variable. Reads are idempotent, so
            // this neither poisons nor guards.
            let rt = rt.ok_or(CompileError::UnsupportedOp("variable"))?;
            let sym = const_sym_id(constants, *idx)?;
            let sym_v = materialize_op_sym_id(fb, reloc_base, reloc_index, sym);
            // GNU's `Bvarref` reads a plain symbol's value cell inline; so does
            // this: the answer `neovm_jit_varref`'s first branch gives, without
            // the call — a slot in range whose redirect is `Plainval` and whose
            // value is bound (an empty slot reads unbound). `nil` answers here
            // too unless the symbol is a dedicated buffer-local, whose `nil`
            // cell means "read the buffer" (decided now: the set is fixed by
            // symbol identity). Everything else takes the shim.
            let res = fb.declare_var(types::I64);
            let slow = fb.create_block();
            let cont = fb.create_block();
            // `NEOVM_JIT_INLINE_VARS=read`: the class-specific read from a
            // baked cell (`inline_vars`); otherwise the plain value-cell read.
            if let Some(site) = (!aot).then(|| super::inline_vars::read_site(sym)).flatten() {
                super::inline_vars::emit_varref_fast(fb, rt, &site, res, slow, cont);
            } else {
                // SAFETY: round-trip of interned ids stored in JIT lowering descriptors (peer seal N8).
                let sym_id = unsafe { neovm_value::intern::SymId::from_raw(sym) };
                let refuse_nil =
                    neovm_edit::buffer::buffer::DedicatedBufferLocal::from_sym_id(sym_id).is_some()
                        || super::inline_vars::is_quit_flag_symbol(sym_id);
                let val = super::intrinsics::emit_symbol_cell_read(fb, rt, sym_v, refuse_nil, slow);
                fb.def_var(res, val);
                fb.ins().jump(cont, &[]);
            }
            // The shim: root live stack values (variable access may allocate).
            // The inline read stored nothing, so the continuation meets both
            // store records.
            fb.switch_to_block(slow);
            fb.seal_block(slow);
            let carry_fast = rootwin_carry_snapshot();
            // Reading a variable leaves the residual stack unchanged. Keep
            // its integers raw and its floats unboxed across the inline read
            // and the continuation; only the fallback needs tagged roots
            // (a flonum is no reference: it is skipped) and a signal
            // snapshot (whose handler entry boxes a flonum).
            let mut tagged = std::borrow::Cow::Borrowed(stack.as_slice());
            let mut tagged_reps = std::borrow::Cow::Borrowed(reps.as_slice());
            for (i, &rep) in reps.iter().enumerate() {
                if rep == SlotRep::RawFixnum {
                    tagged.to_mut()[i] = retag_fixnum(fb, stack[i]);
                    tagged_reps.to_mut()[i] = SlotRep::Tagged;
                }
            }
            let saved = if tagged.is_empty() {
                CondRoots::NONE
            } else {
                emit_model_roots_pre(fb, rt, &tagged, &tagged_reps)
            };
            let vmctx = fb.use_var(rt.vmctx_var);
            let out_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0);
            let varref = rt.refs.get(fb.func, Shim::Varref);
            let call = fb.ins().call(varref, &[vmctx, sym_v, out_addr]);
            let status = fb.inst_results(call)[0];
            emit_cond_residual_roots_post(fb, rt, saved);
            rootwin_carry_meet(&carry_fast);
            let se =
                signal_target_for_site(fb, signal_exit, handlers, pending, &tagged, &tagged_reps);
            let slow_ok = fb.create_block();
            let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
            fb.ins().brif(ok, slow_ok, &[], se, &[]);
            fb.switch_to_block(slow_ok);
            fb.seal_block(slow_ok);
            let result = fb
                .ins()
                .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
            fb.def_var(res, result);
            fb.ins().jump(cont, &[]);
            fb.switch_to_block(cont);
            fb.seal_block(cont);
            stack.push(fb.use_var(res));
            reps.push(SlotRep::Tagged);
        }
        Op::VarSet(idx) => {
            // Assign through the runtime (may run variable watchers — arbitrary
            // lisp — and signal). A side effect: poisons later guards.
            let rt = rt.ok_or(CompileError::UnsupportedOp("variable"))?;
            let sym = const_sym_id(constants, *idx)?;
            let val = stack.pop().ok_or(CompileError::StackUnderflow)?;
            // `NEOVM_JIT_INLINE_VARS=set`: the store inline, the shim below
            // as its slow path (`inline_vars`).
            if let Some(site) = (!aot).then(|| super::inline_vars::set_site(sym)).flatten() {
                let sym_v = materialize_op_sym_id(fb, reloc_base, reloc_index, sym);
                super::inline_vars::lower_varset(
                    fb,
                    rt,
                    &site,
                    sym_v,
                    val,
                    stack,
                    reps,
                    signal_exit,
                    handlers,
                    pending,
                );
                return Ok(());
            }
            let saved = if stack.is_empty() {
                CondRoots::NONE
            } else {
                emit_model_roots_pre(fb, rt, stack, reps)
            };
            let vmctx = fb.use_var(rt.vmctx_var);
            let sym_v = materialize_op_sym_id(fb, reloc_base, reloc_index, sym);
            let varset = rt.refs.get(fb.func, Shim::Varset);
            let call = fb.ins().call(varset, &[vmctx, sym_v, val]);
            let status = fb.inst_results(call)[0];
            emit_cond_residual_roots_post(fb, rt, saved);
            let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
            let cont = fb.create_block();
            let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
            fb.ins().brif(ok, cont, &[], se, &[]);
            fb.switch_to_block(cont);
            fb.seal_block(cont);
        }
        Op::Call(n) | Op::Apply(n) => {
            // `rt` is always present here (`needs_rt` includes Call/Apply).
            // Stack: [func a1 .. aN] -> [result], mirroring the interpreter's
            // Op::Call / Op::Apply; the two differ only in which shim runs
            // (apply spreads its last argument inside the runtime).
            let rt = rt.ok_or(CompileError::UnsupportedOp("call"))?;
            let shim = if matches!(op, Op::Apply(_)) {
                Shim::Apply
            } else {
                Shim::Call
            };
            let n = *n as usize;
            if stack.len() < n + 1 {
                return Err(CompileError::StackUnderflow);
            }
            let args_at = stack.len() - n;
            // Speculated direct call: the callee slot holds a constant symbol
            // whose compile-time binding was a bytecode object or a fixed-arity
            // builtin subr (Apply never speculates).
            let spec = spec.filter(|_| matches!(op, Op::Call(_)));
            // SSA soundness gate: emit the spec shim ONLY when the callee
            // slot's value is provably the site's symbol constant (iconst /
            // reloc-load of its tagged bits). find_spec_sites' abstract stack
            // tracking selected this site; if the lowering cannot re-prove it
            // here, the site silently degrades to the generic call below —
            // never a wrong-callee speculation.
            // A JIT site whose callee crossed a block boundary (its value is a
            // block parameter the proof cannot see through) speculates behind a
            // run-time check of the callee's bits instead (`guarded_sym`): a
            // mismatch takes the plain generic call. Not for AOT (the symbol's
            // bits are relocated there) or inline arithmetic (which deopts).
            let mut guarded_sym: Option<u32> = None;
            let spec = spec.filter(|&(sym, _, _, _, kind)| {
                // A closure source site guards the callee itself, a constant
                // site proves or guards it (below).
                if matches!(kind, SpecCalleeKind::Source | SpecCalleeKind::Constant) {
                    return true;
                }
                if callee_is_symbol_const(fb, stack[args_at - 1], sym, reloc_base, reloc_index) {
                    return true;
                }
                if !aot && !matches!(kind, SpecCalleeKind::ArithIntrinsic { .. }) {
                    guarded_sym = Some(sym);
                    return true;
                }
                tracing::debug!(
                    target: "neovm_jit",
                    sym,
                    "spec site dropped: callee slot not provably the tracked symbol"
                );
                false
            });
            // `NEOVM_JIT_CALL_CENSUS` (JIT only): count the callee's shape
            // first (`call_census`).
            if !aot && jit_call_census_on() {
                super::call_census::emit_site_census(
                    fb,
                    rt,
                    op,
                    spec,
                    &stack[args_at - 1..],
                    reloc_base,
                    reloc_index,
                );
            }
            // LEVEL-B (JIT only): inline logand/logior/logxor/lognot as native ops
            // on the TAGGED fixnum bits, guarded by a fixnum check that DEOPTS —
            // instead of the armed shim's 8-arg call. The fixnum tag is 2
            // (`retag_fixnum = (n<<2)|2`), so `a & b` / `a | b` keep it (2&2=2,
            // 2|2=2), `a ^ b` clears it (2^2=0 → restore with `| 2`), and negating
            // a tagged fixnum yields `lognot` exactly (-a == retag(~n)). A non-fixnum
            // arg deopts to the precise-deopt block, where the interpreter re-runs
            // the REAL call from `pc` (graceful for the odd bignum; a fully mixed
            // loop stays interpreted). Site classification: pure native
            // arithmetic cannot re-enter Lisp, so `FastPathCannotReenter`
            // owes no green entry guard — quit/attention ride the back-edge
            // poll (GNU's own `quitcounter` cadence), and redefinition/
            // debugger/depth revalidate at the next real call or leaf entry
            // (an fset of the callee evicts the leaf via `inline_deps`).
            // The class itself is DERIVED from the effect vocabulary
            // (`intrinsic_fast_path_is_call_free`): a name it does not
            // classify as call-free keeps the armed shim, whose real call
            // revalidates by construction.
            // AOT (`aot`) keeps the shim — its loader owns arm/disarm.
            if jit_inline_arith_on()
                && !aot
                && let Some((sym, _, _, _, SpecCalleeKind::ArithIntrinsic { op })) = spec
                && arith_op_inlines(op)
                && intrinsic_fast_path_is_call_free(neovm_value::intern::resolve_sym(
                    // SAFETY: round-trip of interned ids stored in JIT lowering descriptors (peer seal N8).
                    unsafe { neovm_value::intern::SymId::from_raw(sym) },
                ))
                && super::call_site_inlinable_at(pc)
            {
                let dsite = deopt_site(fb, pc, handlers.len(), stack, reps, deopt_sites);
                let site = InlineSiteReentry::FastPathCannotReenter;
                if let Some(guard) = site.entry_guard() {
                    emit_mir_inline_entry_guard(fb, rt, guard, dsite)?;
                }
                let sp = stack.len();
                let is_lognot = op == ARITH_KIND_LOGNOT as u8;
                let a = stack[sp - if is_lognot { 1 } else { 2 }];
                guard_fixnum(fb, dsite, a, known);
                let res = if is_lognot {
                    // lognot(n) == ~n == -n-1; on the tagged bits: -a == retag(~n).
                    fb.ins().ineg(a)
                } else {
                    let b = stack[sp - 1];
                    guard_fixnum(fb, dsite, b, known);
                    match op {
                        x if x == ARITH_KIND_LOGAND as u8 => fb.ins().band(a, b),
                        x if x == ARITH_KIND_LOGIOR as u8 => fb.ins().bor(a, b),
                        x if x == ARITH_KIND_MOD as u8 => {
                            // GNU Fmod integer branch on the untagged values:
                            // truncated srem, then pull a nonzero result onto
                            // the divisor's side of zero. Zero divisor deopts
                            // (the interpreter re-runs the real call, which
                            // signals arith-error). The result magnitude stays
                            // below |b|, so the retag never overflows.
                            let av = sshr_imm_p(fb, a, FIXNUM_SHIFT as i64);
                            let bv = sshr_imm_p(fb, b, FIXNUM_SHIFT as i64);
                            let nonzero = icmp_imm_p(fb, IntCC::NotEqual, bv, 0);
                            emit_guard(fb, dsite, nonzero);
                            let m = fb.ins().srem(av, bv);
                            let signs = fb.ins().bxor(m, bv);
                            let differ = icmp_imm_p(fb, IntCC::SignedLessThan, signs, 0);
                            let m_nonzero = icmp_imm_p(fb, IntCC::NotEqual, m, 0);
                            let need_fix = fb.ins().band(differ, m_nonzero);
                            let fixed = fb.ins().iadd(m, bv);
                            let floored = fb.ins().select(need_fix, fixed, m);
                            retag_fixnum(fb, floored)
                        }
                        _ => {
                            debug_assert_eq!(op, ARITH_KIND_LOGXOR as u8);
                            // XOR clears the tag bit (2^2=0); restore it.
                            let x = fb.ins().bxor(a, b);
                            bor_imm_p(fb, x, FIXNUM_CHECK_VALUE as i64)
                        }
                    }
                };
                // Drop callee + args, push the tagged fixnum result.
                stack.truncate(args_at - 1);
                reps.truncate(args_at - 1);
                stack.push(res);
                reps.push(SlotRep::Tagged);
                return Ok(());
            }
            // `NEOVM_JIT_LEAF=bcall` (JIT only): a speculated builtin with a
            // Bcall leaf (`gethash`, `plist-get`, `get-char-property`) is
            // called through the leaf's armed trampoline -- register
            // arguments, no roots, no frame on success -- with today's
            // protocol call as its cold reference path. A site whose callee
            // crossed a block boundary (guarded_sym) takes the same leaf
            // behind the same run-time symbol check the general lowering
            // emits; a callee mismatch is the plain call of the actual value.
            if let Some((sym, expected, slot_ptr, _, SpecCalleeKind::SubrGeneral)) = spec
                // SAFETY: `expected` is a valid tagged constant word from the compiled bytecode constant pool.
                && let Some(leaf) = unsafe { super::leaf_abi::bcall_leaf_site(expected, n, aot) }
            {
                return lower_bcall_leaf_site(
                    fb,
                    pc,
                    rt,
                    leaf,
                    BcallLeafSite {
                        sym,
                        expected,
                        slot_ptr,
                        nargs: n,
                        guarded_sym,
                    },
                    stack,
                    reps,
                    signal_exit,
                    handlers,
                    pending,
                    deopt_sites,
                );
            }
            // Inline lowering for small, warm, proven-pure lexical bytecode
            // callees (including omitted `&optional` args, e.g. `org-element-type`):
            // behind the same entry guards as `neovm_jit_call_spec`, with the
            // unchanged shim as its `miss` fallback.
            if let Some((sym, expected, slot_ptr, _, SpecCalleeKind::Bytecode)) = spec
                && guarded_sym.is_none()
                && !aot
                // SAFETY: `expected` is a valid tagged constant word from the compiled bytecode binding.
                && let Some(plan) = unsafe { pure_inline::PureBytecodeInlinePlan::try_build(expected, n) }
            {
                let sym_v = materialize_op_sym_value(fb, reloc_base, reloc_index, sym);
                return pure_inline::lower_pure_bytecode_inline_site(
                    fb,
                    pc,
                    rt,
                    &plan,
                    sym_v,
                    expected,
                    slot_ptr,
                    stack,
                    reps,
                    signal_exit,
                    handlers,
                    pending,
                    deopt_sites,
                );
            }
            // `NEOVM_JIT_DIRECT_CALL` (JIT only): a speculated call of a
            // byte-code callee whose leaf takes exactly these arguments in
            // registers calls it from the site, the shim being its slow path
            // (`direct_call`). Only a site whose callee is provably the
            // symbol constant.
            if let Some((sym, expected, slot_ptr, _, SpecCalleeKind::Bytecode)) = spec
                && guarded_sym.is_none()
                && let Some(site) =
                    // SAFETY: `expected` is a valid tagged constant word from the compiled bytecode constant pool.
                    unsafe { super::direct_call::DirectSite::plan(rt, aot, expected, n) }
            {
                let sym_v = materialize_op_sym_value(fb, reloc_base, reloc_index, sym);
                return lower_direct_call_site(
                    fb,
                    pc,
                    rt,
                    site,
                    sym_v,
                    DirectSiteWords {
                        expected,
                        slot_ptr,
                        nargs: n,
                    },
                    stack,
                    reps,
                    signal_exit,
                    handlers,
                    pending,
                    deopt_sites,
                );
            }
            // `NEOVM_JIT_FEEDBACK` (JIT only): a speculated mapping builtin
            // records its callback (argument 0) at the site first (P2.1 C4).
            if spec.is_some()
                && !aot
                && n > 0
                && let Some(site) = super::call_feedback::recording_site_at(pc, rt)
                // SAFETY: the leaf keeps its source's table alive.
                && unsafe { &*site }.shape() == crate::emacs_core::jit::feedback::SiteShape::CallbackArg
            {
                super::call_feedback::emit_record_call_target(fb, rt, site, stack[args_at]);
            }
            // Pred/EqIncl sites pass their 1–2 args in REGISTERS on the direct
            // path (no spill; their fallback block spills for itself). Every
            // other shape spills the args into the call buffer for its shim.
            let reg_args: Option<SmallVec<[ClifValue; 2]>> = match spec {
                Some((_, _, _, _, kind)) if kind.is_reg_args() => {
                    Some(stack[args_at..].iter().copied().collect())
                }
                _ => {
                    if !aot
                        && n == 2
                        && matches!(spec, Some((_, _, _, _, SpecCalleeKind::Bytecode)))
                    {
                        // Match the bytecode shim's arity-two payload read.
                        // The existing stack slot is eight-byte aligned;
                        // stack_store does not require vector alignment.
                        let pair = fb.ins().splat(types::I64X2, stack[args_at]);
                        let pair = fb.ins().insertlane(pair, stack[args_at + 1], 1);
                        fb.ins().stack_store(rt.ptr_ty, pair, rt.call_args_slot, 0);
                    } else {
                        for (i, &v) in stack[args_at..].iter().enumerate() {
                            fb.ins()
                                .stack_store(rt.ptr_ty, v, rt.call_args_slot, (i * 8) as i32);
                        }
                    }
                    None
                }
            };
            // `NEOVM_JIT_SPEC_SOURCES` (JIT only): a closure source site
            // guards the callee's source identity (`source_slots`), and
            // under `NEOVM_JIT_DIRECT_CALL` calls the leaf from the site.
            let source_identity: Option<u64> = match spec {
                Some((_, identity, _, _, SpecCalleeKind::Source)) => Some(identity),
                _ => None,
            };
            // `NEOVM_JIT_DIRECT_SHAPES=constant` (JIT only): a constant
            // callee's site is a source site of the object's own source; it
            // needs a guard only where the lowering cannot prove the callee
            // slot holds the constant (it crossed a block boundary).
            let constant_guard: Option<Option<u64>> = match spec {
                Some((_, expected, _, _, SpecCalleeKind::Constant)) => Some(
                    (const_value_bits(fb, stack[args_at - 1], reloc_base, reloc_index)
                        != Some(expected))
                    .then_some(expected),
                ),
                _ => None,
            };
            let source_direct = (source_identity.is_some() || constant_guard.is_some())
                .then(|| super::direct_call::DirectSite::plan_source(rt, aot, n))
                .flatten();
            let source_args: SmallVec<[ClifValue; 6]> = if source_direct.is_some() {
                stack[args_at..].iter().copied().collect()
            } else {
                SmallVec::new()
            };
            let func_val = stack[args_at - 1];
            stack.truncate(args_at - 1);
            // What the generic call uses must dominate the guard's edge into
            // it, so a guarded site defines the call buffers first.
            let guarded_buffers = (guarded_sym.is_some()
                || source_identity.is_some()
                || constant_guard.is_some_and(|g| g.is_some()))
            .then(|| {
                (
                    fb.ins().stack_addr(rt.ptr_ty, rt.call_args_slot, 0),
                    fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0),
                    fb.ins().iconst(types::I64, n as i64),
                )
            });
            // The guarded site's check, before anything the speculated path
            // stores: a mismatch enters the generic-fallback block below.
            let guard_generic: Option<Block> = guarded_sym
                .map(|sym| {
                    // SAFETY: round-trip of interned ids stored in JIT lowering descriptors (peer seal N8).
                    let bits =
                        Value::from_sym_id(unsafe { neovm_value::intern::SymId::from_raw(sym) })
                            .bits();
                    #[cfg(test)]
                    let bits = if FORCE_SPEC_GUARD_MISS.with(|c| c.get()) {
                        !bits
                    } else {
                        bits
                    };
                    let is_sym = icmp_imm_p(fb, IntCC::Equal, func_val, bits as i64);
                    let speculated = fb.create_block();
                    let generic = fb.create_block();
                    fb.ins().brif(is_sym, speculated, &[], generic, &[]);
                    fb.switch_to_block(speculated);
                    fb.seal_block(speculated);
                    generic
                })
                .or_else(|| {
                    source_identity.map(|identity| {
                        super::source_slots::emit_source_guard(fb, func_val, identity)
                    })
                })
                .or_else(|| {
                    constant_guard.flatten().map(|expected| {
                        let is_constant = icmp_imm_p(fb, IntCC::Equal, func_val, expected as i64);
                        let speculated = fb.create_block();
                        let generic = fb.create_block();
                        fb.ins().brif(is_constant, speculated, &[], generic, &[]);
                        fb.switch_to_block(speculated);
                        fb.seal_block(speculated);
                        generic
                    })
                })
                // A proven constant site's generic call is its source
                // shim's decline.
                .or_else(|| constant_guard.map(|_| fb.create_block()));
            // Root every value that stays live across the call (the callee +
            // args are rooted by the shim; the constants are rooted by the
            // dispatch seam via the executing function). Pred/EqIncl direct
            // paths SKIP this: their shims are GC-free by contract (they bounce
            // to the fallback block rather than run anything that could
            // allocate), and the fallback block roots for itself.
            let saved = if stack.is_empty() || reg_args.is_some() {
                CondRoots::NONE
            } else {
                emit_model_roots_pre(fb, rt, stack, reps)
            };
            let vmctx = fb.use_var(rt.vmctx_var);
            let (args_addr, out_addr, n_val) = guarded_buffers.unwrap_or_else(|| {
                (
                    fb.ins().stack_addr(rt.ptr_ty, rt.call_args_slot, 0),
                    fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0),
                    fb.ins().iconst(types::I64, n as i64),
                )
            });
            // A JIT predicate site answers its armed hit inline and leaves every
            // other case to the shim below: `type-of`/`cl-type-of` a record
            // (`emit_inline_record_type_of`), `recordp`/`symbol-with-pos-p` a
            // veclike type tag (`emit_inline_type_tag_predicate`) and
            // `autoload-do-load` a non-autoload FUNDEF
            // (`emit_inline_autoload_do_load`). The inline path stores nothing,
            // so the merge meets the shim path's store record with this one.
            let inline_pred = match (spec, &reg_args) {
                (Some((_, _, slot_ptr, _, kind)), Some(args))
                    if !aot && !jit_force_slow_spec() && inline_pred_kind_on(kind) =>
                {
                    let carry = rootwin_carry_snapshot();
                    let slot_v = fb.ins().iconst(types::I64, slot_ptr);
                    let emitted = match kind {
                        SpecCalleeKind::PredTypeOf | SpecCalleeKind::PredClTypeOf => {
                            emit_inline_record_type_of(fb, rt, slot_v, args[0])
                        }
                        SpecCalleeKind::PredSymbolWithPos => emit_inline_type_tag_predicate(
                            fb,
                            rt,
                            slot_v,
                            args[0],
                            neovm_value::tagged::header::VecLikeType::SymbolWithPos as u8,
                        ),
                        SpecCalleeKind::PredRecordp => emit_inline_type_tag_predicate(
                            fb,
                            rt,
                            slot_v,
                            args[0],
                            neovm_value::tagged::header::VecLikeType::Record as u8,
                        ),
                        SpecCalleeKind::PredAutoloadDoLoad => {
                            emit_inline_autoload_do_load(fb, rt, slot_v, args[0])
                        }
                        _ => None,
                    };
                    emitted.map(|(merge, res)| (merge, res, carry))
                }
                _ => None,
            };
            // Subr-kind sites can return STATUS_NEED_GENERIC, which routes to a
            // fallback block that re-does this site as the ORIGINAL generic
            // call; bytecode-kind sites keep their everything-inside-the-shim
            // protocol. `None` = no NEED_GENERIC possible.
            let mut generic_fallback: Option<Block> = guard_generic;
            // `NEOVM_JIT_DIRECT_CALL` (JIT only): a closure source site
            // calls its source's leaf from the site, the source shim being
            // its slow path (`direct_call::DirectCallee::Source`).
            let direct_source_status = match (spec, source_direct) {
                (
                    Some((_, _, slot_ptr, _, SpecCalleeKind::Source | SpecCalleeKind::Constant)),
                    Some(site),
                ) => {
                    let slot_v = fb.ins().iconst(types::I64, slot_ptr);
                    let call = super::direct_call::emit_direct_bytecode_call(
                        fb,
                        rt,
                        &site,
                        &source_args,
                        super::direct_call::DirectCallee::Source { callee: func_val },
                        slot_v,
                    );
                    Some(call.status)
                }
                _ => None,
            };
            let status = if let Some(status) = direct_source_status {
                status
            } else {
                let call = match (spec, reg_args.as_ref()) {
                    // A closure source site's hit, and a constant site: the
                    // source shim, which answers STATUS_NEED_GENERIC for what
                    // its fast path declines.
                    (
                        Some((
                            _,
                            _,
                            slot_ptr,
                            _,
                            SpecCalleeKind::Source | SpecCalleeKind::Constant,
                        )),
                        _,
                    ) => {
                        let slot_v = fb.ins().iconst(types::I64, slot_ptr);
                        super::source_slots::emit_source_call(
                            fb, rt, slot_v, vmctx, func_val, args_addr, n_val, out_addr,
                        )
                    }
                    (Some((sym, expected, slot_ptr, slot_idx, SpecCalleeKind::Bytecode)), _) => {
                        // The callee's frame records the called symbol: the shim
                        // takes its tagged bits.
                        let sym_v = materialize_op_sym_value(fb, reloc_base, reloc_index, sym);
                        let exp_v = materialize_spec_expected(
                            fb,
                            aot,
                            spec_expected_base,
                            expected,
                            slot_idx,
                        );
                        let slot_v =
                            materialize_spec_slot(fb, aot, spec_slot_base, slot_ptr, slot_idx);
                        let call_spec = rt.refs.get(fb.func, Shim::CallSpec);
                        fb.ins().call(
                            call_spec,
                            &[vmctx, sym_v, exp_v, slot_v, args_addr, n_val, out_addr],
                        )
                    }
                    // A `fboundp` site calls the dedicated 4-argument shim
                    // (`neovm_jit_fboundp_spec`): the quit poll, the
                    // debugger/depth gates, the armed-epoch check and the
                    // function-cell read, without the `kind`, `sym` and
                    // `expected` words the generic pred shim carries. A miss
                    // (stale epoch, a non-symbol argument, an armed debugger,
                    // the depth limit) is STATUS_NEED_GENERIC, and the site's
                    // generic fallback resolves the live binding exactly as
                    // before. A site without register-collected args keeps the
                    // generic pred arm below (which refuses it as before).
                    (Some((_, _, slot_ptr, slot_idx, SpecCalleeKind::PredFboundp)), Some(args)) => {
                        // PRESERVE emission order: create the generic-fallback
                        // block FIRST (as the generic subr-kind arm does).
                        if generic_fallback.is_none() {
                            generic_fallback = Some(fb.create_block());
                        }
                        let slot_v =
                            materialize_spec_slot(fb, aot, spec_slot_base, slot_ptr, slot_idx);
                        let f = rt
                            .refs
                            .try_get(fb.func, Shim::FboundpSpec)
                            .ok_or(CompileError::UnsupportedOp("fboundp-spec-refs"))?;
                        fb.ins().call(f, &[vmctx, slot_v, args[0], out_addr])
                    }
                    (Some((sym, expected, slot_ptr, slot_idx, kind)), _) => {
                        // PRESERVE emission order: create the generic-fallback block
                        // FIRST (byte-identical to before B2), then the operands.
                        // A guarded site already made it (both edges enter it).
                        if generic_fallback.is_none() {
                            generic_fallback = Some(fb.create_block());
                        }
                        let sym_v = materialize_op_sym_id(fb, reloc_base, reloc_index, sym);
                        let exp_v = materialize_spec_expected(
                            fb,
                            aot,
                            spec_expected_base,
                            expected,
                            slot_idx,
                        );
                        let slot_v =
                            materialize_spec_slot(fb, aot, spec_slot_base, slot_ptr, slot_idx);
                        // The refs are Some whenever a subr-kind site exists (the
                        // declare is keyed on exactly that condition).
                        match (kind, &reg_args) {
                            (SpecCalleeKind::SubrGeneral, _) => {
                                if let Some(t2) =
                                    // SAFETY: `expected` is a valid tagged constant word from the compiled bytecode constant pool.
                                    unsafe { super::t2_profile::subr_profiler(rt, expected) }
                                {
                                    let f = rt
                                        .refs
                                        .try_get(fb.func, Shim::T2CallSubrProf)
                                        .expect("profiling refs");
                                    let obs = fb.ins().iconst(rt.ptr_ty, t2.obs as i64);
                                    fb.ins().call(
                                        f,
                                        &[
                                            vmctx, sym_v, exp_v, slot_v, args_addr, n_val,
                                            out_addr, obs,
                                        ],
                                    )
                                } else {
                                    let f = rt
                                        .refs
                                        .try_get(fb.func, Shim::CallSubrSpec)
                                        .ok_or(CompileError::UnsupportedOp("subr-spec-refs"))?;
                                    fb.ins().call(
                                        f,
                                        &[vmctx, sym_v, exp_v, slot_v, args_addr, n_val, out_addr],
                                    )
                                }
                            }
                            (
                                SpecCalleeKind::PredRecordp
                                | SpecCalleeKind::PredSymbolWithPos
                                | SpecCalleeKind::PredTypeOf
                                | SpecCalleeKind::PredClTypeOf
                                | SpecCalleeKind::PredFboundp
                                | SpecCalleeKind::PredAutoloadDoLoad,
                                Some(args),
                            ) => {
                                let f = rt
                                    .refs
                                    .try_get(fb.func, Shim::PredSpec)
                                    .ok_or(CompileError::UnsupportedOp("subr-spec-refs"))?;
                                let kind_v = fb.ins().iconst(
                                    types::I64,
                                    match kind {
                                        SpecCalleeKind::PredRecordp => PRED_KIND_RECORDP,
                                        SpecCalleeKind::PredSymbolWithPos => {
                                            PRED_KIND_SYMBOL_WITH_POS_P
                                        }
                                        SpecCalleeKind::PredTypeOf => PRED_KIND_TYPE_OF,
                                        SpecCalleeKind::PredFboundp => PRED_KIND_FBOUNDP,
                                        SpecCalleeKind::PredAutoloadDoLoad => {
                                            PRED_KIND_AUTOLOAD_DO_LOAD
                                        }
                                        _ => PRED_KIND_CL_TYPE_OF,
                                    },
                                );
                                fb.ins().call(
                                    f,
                                    &[vmctx, kind_v, sym_v, exp_v, slot_v, args[0], out_addr],
                                )
                            }
                            (SpecCalleeKind::EqInclProps, Some(args)) => {
                                let f = rt
                                    .refs
                                    .try_get(fb.func, Shim::EqInclPropsSpec)
                                    .ok_or(CompileError::UnsupportedOp("subr-spec-refs"))?;
                                fb.ins().call(
                                    f,
                                    &[vmctx, sym_v, exp_v, slot_v, args[0], args[1], out_addr],
                                )
                            }
                            (SpecCalleeKind::ArithIntrinsic { op }, Some(args)) => {
                                let f = rt
                                    .refs
                                    .try_get(fb.func, Shim::ArithSpec)
                                    .ok_or(CompileError::UnsupportedOp("subr-spec-refs"))?;
                                let kind_v = fb.ins().iconst(types::I64, op as i64);
                                // lognot is 1-arg: pass a dummy `b` (the shim ignores it
                                // for LOGNOT). The 2-arg ops collected both.
                                let b_v = args.get(1).copied().unwrap_or_else(|| {
                                    fb.ins().iconst(types::I64, Value::NIL.bits() as i64)
                                });
                                fb.ins().call(
                                    f,
                                    &[vmctx, kind_v, sym_v, exp_v, slot_v, args[0], b_v, out_addr],
                                )
                            }
                            // Reg-arg kinds always collected their args above.
                            _ => return Err(CompileError::UnsupportedOp("subr-spec-shape")),
                        }
                    }
                    // `NEOVM_JIT_FEEDBACK` (JIT only): a site whose target the
                    // source's call-site table records calls the recording shim
                    // (P2.1 C3/C4); with the knob off there is no such site.
                    (None, _) => match (!aot)
                        .then(|| super::call_feedback::recording_site_at(pc, rt))
                        .flatten()
                    {
                        Some(site) => super::call_feedback::emit_prof_call(
                            fb,
                            rt,
                            matches!(op, Op::Apply(_)),
                            site,
                            vmctx,
                            func_val,
                            args_addr,
                            n_val,
                            out_addr,
                        ),
                        None => {
                            if let Some(call) = super::t2_profile::emit_generic_prof_call(
                                fb,
                                rt,
                                matches!(op, Op::Apply(_)),
                                &[vmctx, func_val, args_addr, n_val, out_addr],
                            ) {
                                call
                            } else {
                                let shim = rt.refs.get(fb.func, shim);
                                fb.ins()
                                    .call(shim, &[vmctx, func_val, args_addr, n_val, out_addr])
                            }
                        }
                    },
                };
                fb.inst_results(call)[0]
            };
            emit_cond_residual_roots_post(fb, rt, saved);
            // STATUS_OK -> continue with the result; STATUS_NEED_GENERIC (subr
            // spec sites only) -> the generic fallback block; anything else is
            // STATUS_SIGNAL -> propagate via the handler-aware signal target.
            let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
            let cont = fb.create_block();
            let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
            if let Some(gen_block) = generic_fallback {
                let check = fb.create_block();
                fb.ins().brif(ok, cont, &[], check, &[]);
                fb.switch_to_block(check);
                fb.seal_block(check);
                let need_gen = fb
                    .ins()
                    .icmp_imm_u(IntCC::Equal, status, STATUS_NEED_GENERIC);
                fb.ins().brif(need_gen, gen_block, &[], se, &[]);
                // Fallback: the ORIGINAL generic Op::Call lowering for this
                // site — spill the register args (if any), root the residual
                // stack, call the plain generic shim on the constant SYMBOL
                // (which resolves the live binding: fset/advice/overrides all
                // take effect), same OK/signal branching.
                fb.switch_to_block(gen_block);
                fb.seal_block(gen_block);
                if let Some(args) = &reg_args {
                    for (i, &v) in args.iter().enumerate() {
                        fb.ins()
                            .stack_store(rt.ptr_ty, v, rt.call_args_slot, (i * 8) as i32);
                    }
                }
                // The fast path may have stored nothing (a reg-args site);
                // the continuation merges both store histories.
                let carry_fast = rootwin_carry_snapshot();
                if guard_generic.is_some() {
                    // The guard's edge skips every store the speculated path
                    // made, so this path may elide none of them.
                    rootwin_carry_reset();
                }
                let saved_gen = if stack.is_empty() {
                    CondRoots::NONE
                } else {
                    emit_model_roots_pre(fb, rt, stack, reps)
                };
                let vmctx_gen = fb.use_var(rt.vmctx_var);
                // A recording site records here too (`NEOVM_JIT_FEEDBACK`):
                // a source site's misses and declines reach the lattice.
                let call_gen = match (!aot)
                    .then(|| super::call_feedback::recording_site_at(pc, rt))
                    .flatten()
                {
                    Some(site) => super::call_feedback::emit_prof_call(
                        fb,
                        rt,
                        matches!(op, Op::Apply(_)),
                        site,
                        vmctx_gen,
                        func_val,
                        args_addr,
                        n_val,
                        out_addr,
                    ),
                    None => {
                        if let Some(call) = super::t2_profile::emit_generic_prof_call(
                            fb,
                            rt,
                            matches!(op, Op::Apply(_)),
                            &[vmctx_gen, func_val, args_addr, n_val, out_addr],
                        ) {
                            call
                        } else {
                            let shim = rt.refs.get(fb.func, shim);
                            fb.ins()
                                .call(shim, &[vmctx_gen, func_val, args_addr, n_val, out_addr])
                        }
                    }
                };
                let status_gen = fb.inst_results(call_gen)[0];
                emit_cond_residual_roots_post(fb, rt, saved_gen);
                rootwin_carry_meet(&carry_fast);
                let se_gen =
                    signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
                let ok_gen = icmp_imm_p(fb, IntCC::Equal, status_gen, STATUS_OK);
                fb.ins().brif(ok_gen, cont, &[], se_gen, &[]);
            } else {
                fb.ins().brif(ok, cont, &[], se, &[]);
            }
            fb.switch_to_block(cont);
            fb.seal_block(cont);
            let result = fb
                .ins()
                .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
            // Release-point revalidation on this calling history only (the
            // inline-pred fast path reaches its merge without a call). The
            // snapshot is resume-AFTER: residual + result at `pc + 1`, so a
            // completed call is never re-executed; `reps` may still carry the
            // popped arguments' entries here, and the spill pairs by prefix
            // exactly as the signal snapshot above does.
            if let Some(epoch) = rt.release_epoch {
                stack.push(result);
                let dsite = deopt_site(fb, pc + 1, handlers.len(), stack, reps, deopt_sites);
                emit_release_revalidation(fb, rt, epoch, dsite);
                stack.pop();
            }
            match inline_pred {
                Some((merge, res, carry)) => {
                    fb.def_var(res, result);
                    fb.ins().jump(merge, &[]);
                    fb.switch_to_block(merge);
                    fb.seal_block(merge);
                    rootwin_carry_meet(&carry);
                    stack.push(fb.use_var(res));
                }
                None => stack.push(result),
            }
        }
        Op::Cons => {
            // `rt` is always present here: analyze_cfg accepts Cons only when the
            // function declares the shims (see `needs_rt` in lower_leaf).
            let rt = rt.ok_or(CompileError::UnsupportedOp("cons"))?;
            let cdr = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let car = stack.pop().ok_or(CompileError::StackUnderflow)?;
            // No rooting at all: the cons shim is pure allocation and never
            // reaches a GC safe point (see `neovm_jit_cons`), so neither
            // car/cdr nor the residual operand stack can be collected under it.
            // JIT code bumps the cons region inline (`heap_inline`), the shim
            // being its cold refill path.
            let result = if rt.inline_alloc {
                super::heap_inline::emit_inline_cons(fb, rt, car, cdr)
            } else {
                let cons = rt.refs.get(fb.func, Shim::Cons);
                let call = fb.ins().call(cons, &[car, cdr]);
                fb.inst_results(call)[0]
            };
            stack.push(result);
        }
        Op::VarBind(idx) => {
            // GNU Bvarbind: specbind(sym, POP). A typed per-buffer forwarder can
            // signal, so branch through the same handler-aware signal target as
            // VarSet. The shim records a bind depth only after a successful
            // store.
            let rt = rt.ok_or(CompileError::UnsupportedOp("variable"))?;
            let sym = const_sym_id(constants, *idx)?;
            let val = stack.pop().ok_or(CompileError::StackUnderflow)?;
            // `NEOVM_JIT_INLINE_VARS=bind`: the bind inline, the shim below
            // as its slow path (`inline_vars`).
            if let Some(bind) = (!aot).then(|| super::inline_vars::bind_site(sym)).flatten() {
                let sym_v = materialize_op_sym_id(fb, reloc_base, reloc_index, sym);
                super::inline_vars::lower_varbind(
                    fb,
                    rt,
                    &bind,
                    sym_v,
                    val,
                    stack,
                    reps,
                    signal_exit,
                    handlers,
                    pending,
                );
                return Ok(());
            }
            let vmctx = fb.use_var(rt.vmctx_var);
            let sym_v = materialize_op_sym_id(fb, reloc_base, reloc_index, sym);
            // The shim runs variable watchers (arbitrary lisp -> GC). `val` is
            // rooted by `specbind` inside the shim, but the remaining operand
            // stack lives only in Cranelift registers — root it across the call
            // (mirrors VarRef/VarSet). This is an exact-root GC: a live Value
            // unrooted across a GC-capable call is a use-after-free.
            let saved = if stack.is_empty() {
                CondRoots::NONE
            } else {
                emit_model_roots_pre(fb, rt, stack, reps)
            };
            let varbind = rt.refs.get(fb.func, Shim::Varbind);
            let call = fb.ins().call(varbind, &[vmctx, sym_v, val]);
            let status = fb.inst_results(call)[0];
            emit_cond_residual_roots_post(fb, rt, saved);
            let cont = fb.create_block();
            let signal =
                signal_target_for_site(fb, signal_exit, handlers, pending, stack.as_slice(), reps);
            let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
            fb.ins().brif(ok, cont, &[], signal, &[]);
            fb.switch_to_block(cont);
            fb.seal_block(cont);
        }
        Op::Unbind(n) => {
            // Unbind the N most recent dynamic bindings. Static analysis
            // guarantees balance, but cleanup Lisp/watchers can still exit.
            let rt = rt.ok_or(CompileError::UnsupportedOp("variable"))?;
            // `NEOVM_JIT_INLINE_VARS=bind`: the pops inline, the shim below
            // as their slow path (`inline_vars`).
            if let Some(plan) = (!aot)
                .then(|| super::inline_vars::unbind_plan(pc, *n))
                .flatten()
            {
                super::inline_vars::lower_unbind(
                    fb,
                    rt,
                    &plan,
                    *n,
                    stack,
                    reps,
                    signal_exit,
                    handlers,
                    pending,
                );
                return Ok(());
            }
            let vmctx = fb.use_var(rt.vmctx_var);
            let n_v = fb.ins().iconst(types::I64, *n as i64);
            // The shim runs unwind-protect cleanups (arbitrary lisp -> GC); root
            // the whole live operand stack across the call.
            let saved = if stack.is_empty() {
                CondRoots::NONE
            } else {
                emit_model_roots_pre(fb, rt, stack, reps)
            };
            let unbind = rt.refs.get(fb.func, Shim::Unbind);
            let call = fb.ins().call(unbind, &[vmctx, n_v]);
            let status = fb.inst_results(call)[0];
            emit_cond_residual_roots_post(fb, rt, saved);
            let cont = fb.create_block();
            let signal =
                signal_target_for_site(fb, signal_exit, handlers, pending, stack.as_slice(), reps);
            let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
            fb.ins().brif(ok, cont, &[], signal, &[]);
            fb.switch_to_block(cont);
            fb.seal_block(cont);
        }
        Op::SaveCurrentBuffer | Op::SaveExcursion | Op::SaveRestriction => {
            // Infallible specpdl records (the interpreter arms mirrored in the
            // shims); restored by the matching Unbind or the frame unwind.
            let rt = rt.ok_or(CompileError::UnsupportedOp("variable"))?;
            let shim = match op {
                Op::SaveCurrentBuffer => Shim::SaveCurrentBuffer,
                Op::SaveExcursion => Shim::SaveExcursion,
                Op::SaveRestriction => Shim::SaveRestriction,
                _ => unreachable!("matched Save* above"),
            };
            let shim = rt.refs.get(fb.func, shim);
            let vmctx = fb.use_var(rt.vmctx_var);
            fb.ins().call(shim, &[vmctx]);
        }
        Op::UnwindProtectPop => {
            // Pop the cleanup form and register the unwind-protect record
            // (infallible; the cleanup runs via the shared unbind machinery).
            let rt = rt.ok_or(CompileError::UnsupportedOp("variable"))?;
            let forms = stack.pop().ok_or(CompileError::StackUnderflow)?;
            let vmctx = fb.use_var(rt.vmctx_var);
            let unwind_protect = rt.refs.get(fb.func, Shim::UnwindProtect);
            fb.ins().call(unwind_protect, &[vmctx, forms]);
        }
        Op::SaveWindowExcursion => {
            // Evaluate the popped body under a window-configuration
            // save/restore via the shim (interpreter arm parity).
            let rt = rt.ok_or(CompileError::UnsupportedOp("builtin"))?;
            let body = stack.pop().ok_or(CompileError::StackUnderflow)?;
            // Root remaining live values: the body runs arbitrary lisp.
            let saved = if stack.is_empty() {
                CondRoots::NONE
            } else {
                emit_model_roots_pre(fb, rt, stack, reps)
            };
            let vmctx = fb.use_var(rt.vmctx_var);
            let out_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0);
            let save_window_excursion = rt.refs.get(fb.func, Shim::SaveWindowExcursion);
            let call = fb
                .ins()
                .call(save_window_excursion, &[vmctx, body, out_addr]);
            let status = fb.inst_results(call)[0];
            emit_cond_residual_roots_post(fb, rt, saved);
            let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
            let cont = fb.create_block();
            let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
            fb.ins().brif(ok, cont, &[], se, &[]);
            fb.switch_to_block(cont);
            fb.seal_block(cont);
            let result = fb
                .ins()
                .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
            stack.push(result);
        }
        Op::Aset => {
            // `neovm_jit_aset` answers VALUE's bits for every `aset` it can run
            // itself — the vector, record and same-width string stores, and
            // `builtin_aset_args` for the other shapes — or `VALUE_SHIM_SIGNAL`
            // (tag 0b001, never a Lisp value). None of that reaches a safe
            // point, so the call roots nothing. Like GNU `Baset`, this runs the
            // primitive directly even when `aset` is redefined or advised.
            let rt = rt.ok_or(CompileError::UnsupportedOp("builtin"))?;
            if stack.len() < 3 {
                return Err(CompileError::StackUnderflow);
            }
            let at = stack.len() - 3;
            let operands = [stack[at], stack[at + 1], stack[at + 2]];
            stack.truncate(at);
            let res = fb.declare_var(types::I64);
            // JIT `aset` of a plain vector or record whose owner the barrier
            // need not see stores inline (`heap_inline::emit_inline_aset`)
            // and jumps to `cont`, created here for it (else below, where
            // the shim-only lowering creates it: the same CLIF with the knob
            // off). The inline path stores nothing in the root window.
            let early_cont = (!aot && jit_inline_heap_write_on()).then(|| fb.create_block());
            let inline_vector_slow = if let Some(cont) = early_cont {
                let slow = fb.create_block();
                super::heap_inline::emit_inline_aset(
                    fb,
                    rt,
                    operands[0],
                    operands[1],
                    operands[2],
                    store_proof.value,
                    slow,
                    res,
                    cont,
                )
                .then(|| {
                    fb.switch_to_block(slow);
                    fb.seal_block(slow);
                    slow
                })
            } else {
                None
            };
            // `NEOVM_JIT_LEAF=string` (I2): a same-width byte store into a
            // string's owned storage, inline; everything else calls the shim.
            // It runs where the vector store declined, so a vector store never pays
            // its string test.
            let inline_string = if !aot && super::jit_leaf_knob().string {
                let merge = fb.create_block();
                let slow = fb.create_block();
                emit_inline_string_aset(fb, rt, operands, slow, res, merge).then(|| {
                    fb.switch_to_block(slow);
                    fb.seal_block(slow);
                    (merge, slow)
                })
            } else {
                None
            };
            // Behind an inline vector store the shim is the cold path: the
            // block that calls it is the string store's miss when one
            // follows (the string test itself stays in line), else the
            // vector store's.
            if let Some(vector_slow) = inline_vector_slow {
                fb.set_cold_block(inline_string.map_or(vector_slow, |(_, slow)| slow));
            }
            let vmctx = fb.use_var(rt.vmctx_var);
            let aset = rt.refs.get(fb.func, Shim::Aset);
            let call = fb
                .ins()
                .call(aset, &[vmctx, operands[0], operands[1], operands[2]]);
            let word = fb.inst_results(call)[0];
            fb.def_var(res, word);
            let cont = early_cont.unwrap_or_else(|| fb.create_block());
            let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
            let is_signal = icmp_imm_p(fb, IntCC::Equal, word, dispatch::VALUE_SHIM_SIGNAL);
            fb.ins().brif(is_signal, se, &[], cont, &[]);

            fb.switch_to_block(cont);
            fb.seal_block(cont);
            if let Some((merge, _)) = inline_string {
                // The inline store stored nothing the root window tracks
                // and started no activation: the continuation keeps the
                // shim path's store record.
                fb.ins().jump(merge, &[]);
                fb.switch_to_block(merge);
                fb.seal_block(merge);
            }
            stack.push(fb.use_var(res));
        }
        Op::CallBuiltin(..) | Op::CallBuiltinSym(..) => {
            // Primitive opcode escape hatch: the Vm::*_for_jit helpers
            // mirror GNU's direct primitive dispatch, writeback and quit poll.
            let rt = rt.ok_or(CompileError::UnsupportedOp("builtin"))?;
            let (variant, sym, nargs): (i64, u32, usize) = match op {
                Op::CallBuiltin(name_idx, n) => {
                    (0, const_sym_id(constants, *name_idx)?, *n as usize)
                }
                Op::CallBuiltinSym(sym, n) => (1, sym.to_raw(), *n as usize),
                _ => unreachable!("matched named-builtin ops above"),
            };
            if stack.len() < nargs {
                return Err(CompileError::StackUnderflow);
            }
            // R2: a Tier-B CallBuiltinSym spec site takes the dispatch-skip fast
            // path (`neovm_jit_cbsym_spec`) with a NEED_GENERIC fallback to THIS
            // op's original general lowering; Tier-A sites (COMMIT 5) take the
            // GC-free read shim; every other named-builtin op keeps the general
            // lowering. As of increment A BOTH JIT and AOT baseline emit take the
            // fast path (CBSym classification is obarray-free) — the `sym`
            // materialize below is AOT-reloc-aware, so the baked shim call reloads
            // the SymId by name under AOT and iconsts it under JIT (byte-identical).
            let cbsym_spec_b = matches!(op, Op::CallBuiltinSym(..))
                && matches!(spec, Some((_, _, _, _, SpecCalleeKind::CbsymTierB)));
            // Tier-A GC-free read (`neovm_jit_cbsym_read`): its OK path returns an
            // IMMEDIATE and never allocates, so the fast path skips residual-stack
            // rooting entirely (like the round-1 predicate shims). `which` is the
            // baked builtin discriminant. NEED_GENERIC still routes to the general
            // fallback (which DOES root, since it can allocate).
            let cbsym_a_which: Option<u8> = if matches!(op, Op::CallBuiltinSym(..)) {
                match spec {
                    Some((_, _, _, _, SpecCalleeKind::CbsymTierA { which })) => Some(which),
                    _ => None,
                }
            } else {
                None
            };
            // Fast point-motion shim (`neovm_jit_cbsym_move`): its OK path
            // returns an immediate and never allocates or calls Lisp, so the
            // fast path skips residual-stack rooting; NEED_GENERIC routes to
            // `generic_fallback` (which roots before calling `NamedBuiltin`).
            let cbsym_m_op: Option<CbsymMoveOp> = if matches!(op, Op::CallBuiltinSym(..)) {
                match spec {
                    Some((_, _, _, _, SpecCalleeKind::CbsymFastMove { op })) => Some(op),
                    _ => None,
                }
            } else {
                None
            };
            let at = stack.len() - nargs;
            for (i, &v) in stack[at..].iter().enumerate() {
                fb.ins()
                    .stack_store(rt.ptr_ty, v, rt.call_args_slot, (i * 8) as i32);
            }
            stack.truncate(at);
            // Root remaining live values (arbitrary lisp may run; the shim roots
            // the operands themselves). Both the Tier-A read shim and fast
            // point-motion shim are GC-free on their OK paths, so they skip
            // residual rooting; their NEED_GENERIC fallback block re-roots for
            // the general call.
            let saved = if stack.is_empty() || cbsym_a_which.is_some() || cbsym_m_op.is_some() {
                CondRoots::NONE
            } else {
                emit_model_roots_pre(fb, rt, stack, reps)
            };
            let vmctx = fb.use_var(rt.vmctx_var);
            // R2-E (must-nail #2): the named-builtin callee SymId is session-specific.
            // The JIT bakes it (`iconst(sym)`); AOT must RELOC it BY NAME — the op's
            // symbol Value was collected into the per-leaf reloc vector, so load its
            // bits from reloc_base[idx] and recover the SymId (`bits >> TAG_BITS`,
            // TAG_SYMBOL==0). Keyed on `reloc_index` presence: the JIT reloc set never
            // contains op-symbols (only heap consts), so JIT always bakes → byte-
            // identical.
            // Shared by the fast-shim call, the direct general call, AND the
            // fallback (all JIT-only when a CBSym spec site exists).
            let sym_v = match reloc_index.get(&((sym as usize) << TAG_BITS | TAG_SYMBOL)) {
                Some(&idx) => {
                    let base = reloc_base.expect("reloc_base set when an op-symbol is reloc'd");
                    let sym_bits =
                        fb.ins()
                            .load(types::I64, MemFlagsData::trusted(), base, (idx * 8) as i32);
                    ushr_imm_p(fb, sym_bits, TAG_BITS as i64)
                }
                None => fb.ins().iconst(types::I64, sym as i64),
            };
            let args_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_args_slot, 0);
            let n_val = fb.ins().iconst(types::I64, nargs as i64);
            let out_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0);
            // Fast path: the Tier-A GC-free read shim or the Tier-B dispatch-skip
            // shim; NEED_GENERIC routes to `generic_fallback` (the ORIGINAL
            // named-builtin call). Everything else keeps the general lowering.
            let mut generic_fallback: Option<Block> = None;
            // A Tier-A read lowers INLINE where the host layout could be
            // proved, performing the load itself instead of calling a shim to
            // perform it -- GNU answers these with one bytecode opcode. The
            // inline sequence yields the same STATUS the shim would, so the
            // OK / NEED_GENERIC merge below is unchanged.
            //
            // JIT ONLY: it bakes host field offsets and a host static's
            // address, neither of which means anything in an AOT object
            // loaded into a different build. `force_cbsym_generic` and the
            // arity are compile-time facts here, so they gate emission rather
            // than costing anything at run time.
            let mut inline_status: Option<ClifValue> = None;
            if let Some(which) = cbsym_a_which
                && !aot
                && !super::force_cbsym_generic()
                && super::dispatch::cbsym_read_accepts_nargs(which, nargs)
            {
                inline_status = emit_inline_cbsym_read(fb, rt, which, sym);
                if inline_status.is_some() {
                    generic_fallback = Some(fb.create_block());
                }
            }
            let call = if inline_status.is_some() {
                None
            } else if let Some(which) = cbsym_a_which {
                generic_fallback = Some(fb.create_block());
                let f = rt
                    .refs
                    .try_get(fb.func, Shim::CbsymRead)
                    .ok_or(CompileError::UnsupportedOp("cbsym-read-refs"))?;
                let which_v = fb.ins().iconst(types::I64, which as i64);
                Some(
                    fb.ins()
                        .call(f, &[vmctx, which_v, sym_v, args_addr, n_val, out_addr]),
                )
            } else if let Some(move_op) = cbsym_m_op {
                generic_fallback = Some(fb.create_block());
                let f = rt
                    .refs
                    .try_get(fb.func, Shim::CbsymMove)
                    .ok_or(CompileError::UnsupportedOp("cbsym-move-refs"))?;
                let which_v = fb.ins().iconst(types::I64, u8::from(move_op) as i64);
                Some(
                    fb.ins()
                        .call(f, &[vmctx, which_v, sym_v, args_addr, n_val, out_addr]),
                )
            } else if cbsym_spec_b {
                generic_fallback = Some(fb.create_block());
                let f = rt
                    .refs
                    .try_get(fb.func, Shim::CbsymSpec)
                    .ok_or(CompileError::UnsupportedOp("cbsym-spec-refs"))?;
                Some(
                    fb.ins()
                        .call(f, &[vmctx, sym_v, args_addr, n_val, out_addr]),
                )
            } else {
                let variant_v = fb.ins().iconst(types::I64, variant);
                let named_builtin = rt.refs.get(fb.func, Shim::NamedBuiltin);
                Some(fb.ins().call(
                    named_builtin,
                    &[vmctx, variant_v, sym_v, args_addr, n_val, out_addr],
                ))
            };
            let status = match (inline_status, call) {
                (Some(status), _) => status,
                (None, Some(call)) => fb.inst_results(call)[0],
                (None, None) => unreachable!("a call is emitted unless the read inlined"),
            };
            emit_cond_residual_roots_post(fb, rt, saved);
            let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
            let cont = fb.create_block();
            let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
            if let Some(gen_block) = generic_fallback {
                // STATUS_OK -> cont; STATUS_NEED_GENERIC -> the general CBSym
                // lowering; anything else -> STATUS_SIGNAL via the signal target.
                let check = fb.create_block();
                fb.ins().brif(ok, cont, &[], check, &[]);
                fb.switch_to_block(check);
                fb.seal_block(check);
                let need_gen = fb
                    .ins()
                    .icmp_imm_u(IntCC::Equal, status, STATUS_NEED_GENERIC);
                fb.ins().brif(need_gen, gen_block, &[], se, &[]);
                // Fallback: the ORIGINAL general CBSym lowering (variant 1 ->
                // `Vm::callbuiltinsym_for_jit`). The fast shim left the args in
                // `call_args_slot` untouched, so reuse `args_addr`; the residual
                // stack was restored above, so re-root it around this call.
                fb.switch_to_block(gen_block);
                fb.seal_block(gen_block);
                // A Tier-A fast path stored nothing; the continuation merges
                // both store histories.
                let carry_fast = rootwin_carry_snapshot();
                let saved_gen = if stack.is_empty() {
                    CondRoots::NONE
                } else {
                    emit_model_roots_pre(fb, rt, stack, reps)
                };
                let vmctx_gen = fb.use_var(rt.vmctx_var);
                let variant_gen = fb.ins().iconst(types::I64, variant);
                let named_builtin = rt.refs.get(fb.func, Shim::NamedBuiltin);
                let call_gen = fb.ins().call(
                    named_builtin,
                    &[vmctx_gen, variant_gen, sym_v, args_addr, n_val, out_addr],
                );
                let status_gen = fb.inst_results(call_gen)[0];
                emit_cond_residual_roots_post(fb, rt, saved_gen);
                rootwin_carry_meet(&carry_fast);
                let se_gen =
                    signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
                let ok_gen = icmp_imm_p(fb, IntCC::Equal, status_gen, STATUS_OK);
                fb.ins().brif(ok_gen, cont, &[], se_gen, &[]);
            } else {
                fb.ins().brif(ok, cont, &[], se, &[]);
            }
            fb.switch_to_block(cont);
            fb.seal_block(cont);
            let result = fb
                .ins()
                .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
            stack.push(result);
        }
        Op::List(n) => {
            // N-ary list builder — infallible allocation through the shim
            // (the interpreter's Value::list_from_slice on the stack slice).
            let rt = rt.ok_or(CompileError::UnsupportedOp("builtin"))?;
            let n = *n as usize;
            if stack.len() < n {
                return Err(CompileError::StackUnderflow);
            }
            let at = stack.len() - n;
            for (i, &v) in stack[at..].iter().enumerate() {
                fb.ins()
                    .stack_store(rt.ptr_ty, v, rt.call_args_slot, (i * 8) as i32);
            }
            stack.truncate(at);
            // Root remaining live values (the allocation may GC; the shim
            // roots the operands themselves).
            let saved = if stack.is_empty() {
                CondRoots::NONE
            } else {
                emit_model_roots_pre(fb, rt, stack, reps)
            };
            let args_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_args_slot, 0);
            let n_val = fb.ins().iconst(types::I64, n as i64);
            let list = rt.refs.get(fb.func, Shim::List);
            let call = fb.ins().call(list, &[args_addr, n_val]);
            let result = fb.inst_results(call)[0];
            emit_cond_residual_roots_post(fb, rt, saved);
            stack.push(result);
        }
        other => {
            // Slice-shaped builtins (nconc/concat/substring): spill the
            // operands and call the generic slice shim with the table index
            // baked in — the SAME builtins::*_slice function the interpreter
            // arm calls.
            if let Some((nargs, idx)) = slice_builtin_spec(other) {
                let rt = rt.ok_or(CompileError::UnsupportedOp("builtin"))?;
                if stack.len() < nargs {
                    return Err(CompileError::StackUnderflow);
                }
                let at = stack.len() - nargs;
                for (i, &v) in stack[at..].iter().enumerate() {
                    fb.ins()
                        .stack_store(rt.ptr_ty, v, rt.call_args_slot, (i * 8) as i32);
                }
                stack.truncate(at);
                let saved = if stack.is_empty() {
                    CondRoots::NONE
                } else {
                    emit_model_roots_pre(fb, rt, stack, reps)
                };
                let idx_v = fb.ins().iconst(types::I64, idx as i64);
                let args_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_args_slot, 0);
                let n_val = fb.ins().iconst(types::I64, nargs as i64);
                let out_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0);
                let builtin_slice = rt.refs.get(fb.func, Shim::BuiltinSlice);
                let call = fb
                    .ins()
                    .call(builtin_slice, &[idx_v, args_addr, n_val, out_addr]);
                let status = fb.inst_results(call)[0];
                emit_cond_residual_roots_post(fb, rt, saved);
                let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
                let cont = fb.create_block();
                let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
                fb.ins().brif(ok, cont, &[], se, &[]);
                fb.switch_to_block(cont);
                fb.seal_block(cont);
                let result = fb
                    .ins()
                    .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
                stack.push(result);
                return Ok(());
            }
            // Direct-builtin ops: pop the operands, root the rest of the live
            // frame, and call the arity-shaped generic shim with the table
            // index baked in — the shim invokes the SAME builtins::* function
            // the interpreter arm calls.
            let Some((arity, idx)) = direct_builtin_spec(other) else {
                return Err(CompileError::UnsupportedOp(op_category(other)));
            };
            let rt = rt.ok_or(CompileError::UnsupportedOp("builtin"))?;
            let arity = arity as usize;
            if stack.len() < arity {
                return Err(CompileError::StackUnderflow);
            }
            let at = stack.len() - arity;
            let operands: Vec<ClifValue> = stack[at..].to_vec();
            stack.truncate(at);
            // `NEOVM_JIT_INTRINSICS` (JIT only): an inline fast path in front
            // of the call below, which becomes its miss path
            // (`intrinsics::finish` joins the two results).
            let prefix = super::intrinsics::emit_prefix(fb, rt, other, &operands, aot);
            // `NEOVM_JIT_LEAF=opcode` (JIT only): call the op's leaf builtin
            // through its bare trampoline -- register arguments, the result's
            // own bits or a tag-`001` sentinel, no table index, status word or
            // result slot. A leaf cannot collect or run Lisp, so, like the
            // value shims below, the site roots nothing and stores nothing.
            if let Some(id) = super::leaf_abi::opcode_leaf_site(other, aot) {
                let word = super::leaf_abi::emit_bare_leaf_call(fb, rt, id, &operands);
                let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
                let cont = fb.create_block();
                let is_signal = icmp_imm_p(fb, IntCC::Equal, word, super::leaf_abi::LEAF_SIGNAL);
                fb.ins().brif(is_signal, se, &[], cont, &[]);
                fb.switch_to_block(cont);
                fb.seal_block(cont);
                let result = super::intrinsics::finish(fb, prefix, word);
                stack.push(result);
                return Ok(());
            }
            let value_shim = match other {
                Op::Aref => Some(Shim::Aref),
                Op::Memq => Some(Shim::Memq),
                Op::Assq => Some(Shim::Assq),
                Op::Setcar => Some(Shim::Setcar),
                Op::Setcdr => Some(Shim::Setcdr),
                _ => None,
            };
            if let Some(value_shim) = value_shim {
                let value_shim = rt.refs.get(fb.func, value_shim);
                // `neovm_jit_aref`/`_memq`/`_assq`/`_setcar`/`_setcdr` answer
                // the result's bits or VALUE_SHIM_SIGNAL (tag 0b001, never a
                // Lisp value). GC-free like the pure table entries they stand
                // in for: no roots.
                //
                // JIT `aref` of a plain vector or record at an in-range fixnum
                // index reads the slot inline and calls the shim for anything
                // else (see `emit_inline_aref`); JIT `setcar`/`setcdr` of a
                // cons outside the write barrier's window store inline
                // (`heap_inline::emit_inline_cons_store`), the shim becoming
                // the cold path.
                let mut inline_aref = if matches!(other, Op::Aref) && !aot && jit_inline_aref_on() {
                    let merge = fb.create_block();
                    let slow = fb.create_block();
                    let res = fb.declare_var(types::I64);
                    emit_inline_aref(fb, operands[0], operands[1], slow, res, merge).then(|| {
                        fb.switch_to_block(slow);
                        fb.seal_block(slow);
                        (merge, res)
                    })
                } else if matches!(other, Op::Setcar | Op::Setcdr)
                    && !aot
                    && jit_inline_heap_write_on()
                {
                    let merge = fb.create_block();
                    let slow = fb.create_block();
                    let res = fb.declare_var(types::I64);
                    super::heap_inline::emit_explicit_cons_store_with_proof(
                        fb,
                        rt,
                        operands[0],
                        operands[1],
                        matches!(other, Op::Setcdr),
                        slow,
                        res,
                        merge,
                        store_proof,
                    );
                    fb.switch_to_block(slow);
                    fb.seal_block(slow);
                    fb.set_cold_block(slow);
                    Some((merge, res))
                } else {
                    None
                };
                // `NEOVM_JIT_LEAF=string` (I1): a one-byte-per-character
                // string's character, inline, where the vector test failed.
                if matches!(other, Op::Aref) && !aot && super::jit_leaf_knob().string {
                    let (merge, res) = inline_aref
                        .unwrap_or_else(|| (fb.create_block(), fb.declare_var(types::I64)));
                    let slow = fb.create_block();
                    if emit_inline_string_aref(fb, operands[0], operands[1], slow, res, merge) {
                        fb.switch_to_block(slow);
                        fb.seal_block(slow);
                        inline_aref = Some((merge, res));
                    }
                }
                let vmctx = fb.use_var(rt.vmctx_var);
                let call = fb
                    .ins()
                    .call(value_shim, &[vmctx, operands[0], operands[1]]);
                let word = fb.inst_results(call)[0];
                let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
                let cont = fb.create_block();
                let is_signal = icmp_imm_p(fb, IntCC::Equal, word, dispatch::VALUE_SHIM_SIGNAL);
                fb.ins().brif(is_signal, se, &[], cont, &[]);
                fb.switch_to_block(cont);
                fb.seal_block(cont);
                match inline_aref {
                    Some((merge, res)) => {
                        debug_assert!(prefix.is_none(), "one inline path per site");
                        fb.def_var(res, word);
                        fb.ins().jump(merge, &[]);
                        fb.switch_to_block(merge);
                        fb.seal_block(merge);
                        stack.push(fb.use_var(res));
                    }
                    None => {
                        let result = super::intrinsics::finish(fb, prefix, word);
                        stack.push(result);
                    }
                }
                return Ok(());
            }
            // Root remaining live values (the builtin may allocate/GC; the
            // shim roots the operands themselves) — unless the builtin cannot
            // collect at all (`dispatch::JitBuiltin2Pure`). Such a site stores
            // nothing and cannot start a nested activation, so the root-window
            // store record stays exact across it (`RootWinCarry` rule 1 applies
            // only to sites that can).
            let gc_free = match arity {
                1 => dispatch::JIT_BUILTIN1_PURE[idx].is_some(),
                2 => dispatch::JIT_BUILTIN2_PURE[idx].is_some(),
                _ => false,
            };
            let saved = if stack.is_empty() || gc_free {
                CondRoots::NONE
            } else {
                emit_model_roots_pre(fb, rt, stack, reps)
            };
            let vmctx = fb.use_var(rt.vmctx_var);
            let idx_v = fb.ins().iconst(types::I64, idx as i64);
            let out_addr = fb.ins().stack_addr(rt.ptr_ty, rt.call_result_slot, 0);
            let shim = rt.refs.get(
                fb.func,
                match arity {
                    1 => Shim::Builtin1,
                    2 => Shim::Builtin2,
                    _ => Shim::Builtin3,
                },
            );
            let mut call_args = vec![vmctx, idx_v];
            call_args.extend(operands);
            call_args.push(out_addr);
            let call = fb.ins().call(shim, &call_args);
            let status = fb.inst_results(call)[0];
            emit_cond_residual_roots_post(fb, rt, saved);
            let se = signal_target_for_site(fb, signal_exit, handlers, pending, stack, reps);
            let cont = fb.create_block();
            let ok = icmp_imm_p(fb, IntCC::Equal, status, STATUS_OK);
            fb.ins().brif(ok, cont, &[], se, &[]);
            fb.switch_to_block(cont);
            fb.seal_block(cont);
            let result = fb
                .ins()
                .stack_load(rt.ptr_ty, types::I64, rt.call_result_slot, 0);
            let result = super::intrinsics::finish(fb, prefix, result);
            stack.push(result);
        }
    }
    Ok(())
}

mod bool_lowering;
pub(crate) use bool_lowering::lower_simple_op_with_store_proof_and_result;

/// Read one final-capability-certified plain array slot, with current backing.
/// Threading: physical words belong to the current compiler/activation; this
/// helper publishes no cache and holds no address across a safepoint or event.
/// The caller proves successful type/index/current-length guards independently.
pub(crate) fn emit_verified_plain_aref(
    fb: &mut FunctionBuilder,
    array: ClifValue,
    index: ClifValue,
    index_rep: SlotRep,
) -> Result<(ClifValue, SlotRep), CompileError> {
    if !jit_opt_passes().range
        || !jit_inline_aref_on()
        || jit_aref_slot0_on()
        || fb.func.dfg.value_type(array) != types::I64
        || fb.func.dfg.value_type(index) != types::I64
        || !matches!(index_rep, SlotRep::Tagged | SlotRep::RawFixnum)
    {
        return Err(CompileError::UnsupportedOp("opt-array:plain-read-contract"));
    }
    let layout = super::jit_layout::heap::plain_array_offsets()
        .ok_or(CompileError::UnsupportedOp("opt-array:layout"))?;
    let object = band_imm_p(fb, array, !(TAG_MASK as i64));
    // Fresh backing even when numerical bounds are eliminated. The mapped
    // storage case reads its current slice; mutation/COW goes through the
    // existing barrier path and invalidates layout epochs in the IR.
    let slots = fb
        .ins()
        .load(types::I64, MemFlagsData::trusted(), object, layout.slots);
    let raw_index = match index_rep {
        SlotRep::Tagged => sshr_imm_p(fb, index, FIXNUM_SHIFT as i64),
        SlotRep::RawFixnum => index,
        _ => unreachable!("checked scalar representation"),
    };
    let byte_offset = ishl_imm_p(fb, raw_index, layout.element_shift);
    let slot = fb.ins().iadd(slots, byte_offset);
    let element = fb.ins().load(types::I64, MemFlagsData::trusted(), slot, 0);
    Ok((element, SlotRep::Tagged))
}

/// Carrier park: reset per-function lowering scratch and counters.
pub(crate) fn reset_carrier_tls() {
    GUARD_COUNT.with(|slot| slot.set(0));
    UNTAG_COUNT.with(|slot| slot.set(0));
    RETAG_COUNT.with(|slot| slot.set(0));
    ACTIVE_REGALLOC.with(|slot| slot.set(RegallocChoice::Full));
    ROOTWIN_CARRY.with(|carry| {
        carry.stored.borrow_mut().clear();
        carry.counts.set(RootWinCounts::ZERO);
    });
    IMM_POOL.with(|pool| pool.borrow_mut().clear());
    ACTIVE_REGION.with(|slot| *slot.borrow_mut() = None);
    LAST_IR_STATS.with(|slot| slot.set((0, 0, 0, 0)));
    FLONUM_CENSUS.with(|slot| slot.set(FlonumCensus::default()));
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix_debug(h, ACTIVE_REGALLOC.with(|slot| slot.get()));
    neovm_value::tls_fingerprint::mix(h, ACTIVE_REGION.with(|slot| slot.borrow().is_some() as u64));
    neovm_value::tls_fingerprint::mix_debug(h, FLONUM_CENSUS.with(|slot| slot.get()));
    neovm_value::tls_fingerprint::mix(h, GUARD_COUNT.with(|slot| slot.get() as u64));
    neovm_value::tls_fingerprint::mix(h, IMM_POOL.with(|slot| slot.borrow().len() as u64));
    neovm_value::tls_fingerprint::mix_debug(h, LAST_IR_STATS.with(|slot| slot.get()));
    neovm_value::tls_fingerprint::mix(h, RETAG_COUNT.with(|slot| slot.get() as u64));
    neovm_value::tls_fingerprint::mix(h, ROOTWIN_CARRY.with(|c| c.stored.borrow().len() as u64));
    neovm_value::tls_fingerprint::mix(h, UNTAG_COUNT.with(|slot| slot.get() as u64));
}
