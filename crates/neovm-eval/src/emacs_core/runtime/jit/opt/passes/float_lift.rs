//! Pointer-free floating-point arithmetic/comparison lifting and unboxed
//! `Rep::RawF64` representation selection for the `jit/opt/` pipeline.
//!
//! Threading: the caller exclusively owns `Func` and supplies immutable per-PC
//! `NumericFeedback` and front-captured `sqrt` call-site PCs. Never reads TLS,
//! mutators, or Lisp heap objects.

use std::collections::{HashMap, HashSet};

use crate::emacs_core::bytecode::Op;
use crate::emacs_core::jit::NumericFeedback;
use neovm_value::value::Value as LispValue;

use super::super::{
    ir::*,
    mem::{AliasClass, Effects},
    types::TypeSet,
    verify::VerifyError,
};

/// Diagnostics from [`run`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FloatLiftStats {
    pub(crate) lifted_arithmetic: usize,
    pub(crate) lifted_comparisons: usize,
    pub(crate) lifted_sqrt: usize,
    pub(crate) type_guards: usize,
}

/// Diagnostics from [`unbox_floats`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FloatUnboxStats {
    pub(crate) cancelled_loads: usize,
    pub(crate) elided_checks: usize,
    pub(crate) unboxed_phis: usize,
    pub(crate) elided_allocs: usize,
}

#[derive(Clone, Copy)]
enum FloatOp {
    Add,
    Sub,
    Mul,
    Div,
    Add1,
    Sub1,
    Negate,
    Compare(Cmp),
    Sqrt,
}

fn select_float_op(
    func: &Func,
    inst: &InstData,
    feedback: &[NumericFeedback],
    sqrt_sites: &HashSet<u32>,
) -> Option<FloatOp> {
    let fb = feedback
        .get(inst.pc as usize)
        .copied()
        .unwrap_or(NumericFeedback::FixnumOnly);
    let has_known_float_arg = inst.args.iter().any(|&v| {
        func.resolve(v)
            .is_some_and(|r| func.values[r.index()].ty.is_subset(TypeSet::FLOAT))
    });
    match &inst.op {
        Opcode::Opaque(Op::Call(1)) if sqrt_sites.contains(&inst.pc) && inst.args.len() == 2 => {
            Some(FloatOp::Sqrt)
        }
        Opcode::Opaque(op)
            if fb == NumericFeedback::Float
                || (fb != NumericFeedback::Other && has_known_float_arg) =>
        {
            match op {
                Op::Add => Some(FloatOp::Add),
                Op::Sub => Some(FloatOp::Sub),
                Op::Mul => Some(FloatOp::Mul),
                Op::Div => Some(FloatOp::Div),
                Op::Add1 => Some(FloatOp::Add1),
                Op::Sub1 => Some(FloatOp::Sub1),
                Op::Negate => Some(FloatOp::Negate),
                Op::Lss => Some(FloatOp::Compare(Cmp::Lt)),
                Op::Leq => Some(FloatOp::Compare(Cmp::Le)),
                Op::Gtr => Some(FloatOp::Compare(Cmp::Gt)),
                Op::Geq => Some(FloatOp::Compare(Cmp::Ge)),
                Op::Eqlsign => Some(FloatOp::Compare(Cmp::Eq)),
                _ => None,
            }
        }
        Opcode::OpaqueBool(op)
            if fb == NumericFeedback::Float
                || (fb != NumericFeedback::Other && has_known_float_arg) =>
        {
            match op {
                Op::Lss => Some(FloatOp::Compare(Cmp::Lt)),
                Op::Leq => Some(FloatOp::Compare(Cmp::Le)),
                Op::Gtr => Some(FloatOp::Compare(Cmp::Gt)),
                Op::Geq => Some(FloatOp::Compare(Cmp::Ge)),
                Op::Eqlsign => Some(FloatOp::Compare(Cmp::Eq)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// If `val` is a compile-time immediate fixnum constant within exact IEEE-754
/// `f64` integer precision (`|k| <= 2^53`), return its `i64` payload.
fn exact_f64_const_fixnum(func: &Func, val: Value) -> Option<i64> {
    let r = func.resolve(val)?;
    let ValueDef::Inst(id) = func.values[r.index()].def else {
        return None;
    };
    let Opcode::Const(idx) = func.insts[id.index()].op else {
        return None;
    };
    let bits = *func.consts.get(idx as usize)?;
    // SAFETY: inspecting immediate fixnum tag bits only, never dereferencing.
    let lisp = unsafe { LispValue::from_bits(bits.0 as usize) };
    let n = lisp.as_fixnum()?;
    (n.unsigned_abs() <= (1u64 << 53)).then_some(n)
}

fn push_inst(
    func: &mut Func,
    ordered: &mut Vec<Inst>,
    mut data: InstData,
    ty: TypeSet,
    rep: Rep,
) -> Value {
    let inst = Inst(func.insts.len() as u32);
    let val = Value(func.values.len() as u32);
    data.result = Some(val);
    func.values.push(ValueData {
        ty,
        rep,
        def: ValueDef::Inst(inst),
    });
    func.insts.push(data);
    ordered.push(inst);
    val
}

fn ensure_float_checked(
    func: &mut Func,
    ordered: &mut Vec<Inst>,
    val: Value,
    original: &InstData,
    stats: &mut FloatLiftStats,
) -> Value {
    let resolved = func.resolve(val).unwrap_or(val);
    let vd = &func.values[resolved.index()];
    if vd.rep == Rep::RawF64 {
        return resolved;
    }
    if vd.ty.is_subset(TypeSet::FLOAT) {
        return resolved;
    }
    stats.type_guards += 1;
    push_inst(
        func,
        ordered,
        InstData {
            op: Opcode::CheckType(TypeSet::FLOAT),
            args: vec![resolved],
            result: None,
            eff: Effects::MAY_DEOPT,
            mem: AliasClass::None,
            frame: original.frame,
            pc: original.pc,
        },
        TypeSet::FLOAT,
        Rep::Tagged,
    )
}

fn load_f64_from_checked(func: &mut Func, ordered: &mut Vec<Inst>, val: Value, pc: u32) -> Value {
    let resolved = func.resolve(val).unwrap_or(val);
    if func.values[resolved.index()].rep == Rep::RawF64 {
        return resolved;
    }
    push_inst(
        func,
        ordered,
        InstData {
            op: Opcode::LoadF64,
            args: vec![resolved],
            result: None,
            eff: Effects::PURE,
            mem: AliasClass::None,
            frame: None,
            pc,
        },
        TypeSet::FLOAT,
        Rep::RawF64,
    )
}

fn fixnum_const_to_f64(func: &mut Func, ordered: &mut Vec<Inst>, val: Value, pc: u32) -> Value {
    let resolved = func.resolve(val).unwrap_or(val);
    let rep = func.values[resolved.index()].rep;
    let fix = match rep {
        Rep::TaggedFix | Rep::RawInt => resolved,
        Rep::Tagged => push_inst(
            func,
            ordered,
            InstData {
                op: Opcode::Refine(TypeSet::FIXNUM),
                args: vec![resolved],
                result: None,
                eff: Effects::PURE,
                mem: AliasClass::None,
                frame: None,
                pc,
            },
            TypeSet::FIXNUM,
            Rep::TaggedFix,
        ),
        _ => resolved,
    };
    push_inst(
        func,
        ordered,
        InstData {
            op: Opcode::F64FromFix,
            args: vec![fix],
            result: None,
            eff: Effects::PURE,
            mem: AliasClass::None,
            frame: None,
            pc,
        },
        TypeSet::FLOAT,
        Rep::RawF64,
    )
}

/// Lift `NumericFeedback::Float` arithmetic/comparisons and verified `sqrt`
/// call sites into explicit `CheckType(FLOAT) -> LoadF64 -> F64* -> AllocFloat`
/// SSA instructions. Transactional: verifies the candidate before committing.
pub(crate) fn run(
    func: &mut Func,
    feedback: &[NumericFeedback],
    sqrt_sites: &HashSet<u32>,
) -> Result<FloatLiftStats, VerifyError> {
    func.verify()?;
    if !func
        .insts
        .iter()
        .any(|d| select_float_op(func, d, feedback, sqrt_sites).is_some())
    {
        return Ok(FloatLiftStats::default());
    }
    let mut candidate = func.clone();
    let mut consts_vec: Vec<ValueBits> = candidate.consts.to_vec();
    let mut const_one_idx: Option<u32> = None;
    let mut stats = FloatLiftStats::default();

    for b_idx in 0..candidate.blocks.len() {
        let old = std::mem::take(&mut candidate.blocks[b_idx].insts);
        let mut ordered = Vec::with_capacity(old.len());
        for inst_id in old {
            let original = candidate.insts[inst_id.index()].clone();
            let Some(kind) = select_float_op(&candidate, &original, feedback, sqrt_sites) else {
                ordered.push(inst_id);
                continue;
            };
            let Some(result) = original.result else {
                ordered.push(inst_id);
                continue;
            };
            match kind {
                FloatOp::Sqrt => {
                    let arg = original.args[1];
                    let raw_in = {
                        let resolved = candidate.resolve(arg).unwrap_or(arg);
                        let vd = &candidate.values[resolved.index()];
                        if vd.rep == Rep::RawF64 {
                            resolved
                        } else if vd.ty.is_subset(TypeSet::FLOAT) {
                            load_f64_from_checked(
                                &mut candidate,
                                &mut ordered,
                                resolved,
                                original.pc,
                            )
                        } else {
                            stats.type_guards += 1;
                            push_inst(
                                &mut candidate,
                                &mut ordered,
                                InstData {
                                    op: Opcode::UnboxF64,
                                    args: vec![resolved],
                                    result: None,
                                    eff: Effects::MAY_DEOPT,
                                    mem: AliasClass::None,
                                    frame: original.frame,
                                    pc: original.pc,
                                },
                                TypeSet::FLOAT,
                                Rep::RawF64,
                            )
                        }
                    };
                    let raw_out = push_inst(
                        &mut candidate,
                        &mut ordered,
                        InstData {
                            op: Opcode::F64Sqrt,
                            args: vec![raw_in],
                            result: None,
                            eff: Effects::PURE,
                            mem: AliasClass::None,
                            frame: None,
                            pc: original.pc,
                        },
                        TypeSet::FLOAT,
                        Rep::RawF64,
                    );
                    let data = &mut candidate.insts[inst_id.index()];
                    data.op = Opcode::AllocFloat;
                    data.args = vec![raw_out];
                    data.eff = Effects::ALLOCATES;
                    data.mem = AliasClass::None;
                    data.frame = None;
                    candidate.values[result.index()].ty = TypeSet::FLOAT;
                    candidate.values[result.index()].rep = Rep::Tagged;
                    ordered.push(inst_id);
                    stats.lifted_sqrt += 1;
                }
                FloatOp::Negate | FloatOp::Add1 | FloatOp::Sub1 => {
                    if original.args.len() != 1 {
                        ordered.push(inst_id);
                        continue;
                    }
                    let arg = original.args[0];
                    if candidate.values[candidate.resolve(arg).unwrap_or(arg).index()]
                        .ty
                        .meet(TypeSet::FLOAT)
                        .is_bottom()
                    {
                        ordered.push(inst_id);
                        continue;
                    }
                    let checked = ensure_float_checked(
                        &mut candidate,
                        &mut ordered,
                        arg,
                        &original,
                        &mut stats,
                    );
                    let raw_in =
                        load_f64_from_checked(&mut candidate, &mut ordered, checked, original.pc);
                    let raw_out = if matches!(kind, FloatOp::Negate) {
                        push_inst(
                            &mut candidate,
                            &mut ordered,
                            InstData {
                                op: Opcode::F64Neg,
                                args: vec![raw_in],
                                result: None,
                                eff: Effects::PURE,
                                mem: AliasClass::None,
                                frame: None,
                                pc: original.pc,
                            },
                            TypeSet::FLOAT,
                            Rep::RawF64,
                        )
                    } else {
                        let one_idx = *const_one_idx.get_or_insert_with(|| {
                            let idx = consts_vec.len() as u32;
                            consts_vec.push(ValueBits::from_value(LispValue::fixnum(1)));
                            idx
                        });
                        let one_fix = push_inst(
                            &mut candidate,
                            &mut ordered,
                            InstData {
                                op: Opcode::Const(one_idx),
                                args: vec![],
                                result: None,
                                eff: Effects::PURE,
                                mem: AliasClass::None,
                                frame: None,
                                pc: original.pc,
                            },
                            TypeSet::FIXNUM,
                            Rep::TaggedFix,
                        );
                        let one_f64 = push_inst(
                            &mut candidate,
                            &mut ordered,
                            InstData {
                                op: Opcode::F64FromFix,
                                args: vec![one_fix],
                                result: None,
                                eff: Effects::PURE,
                                mem: AliasClass::None,
                                frame: None,
                                pc: original.pc,
                            },
                            TypeSet::FLOAT,
                            Rep::RawF64,
                        );
                        let fop = if matches!(kind, FloatOp::Add1) {
                            Opcode::F64Add
                        } else {
                            Opcode::F64Sub
                        };
                        push_inst(
                            &mut candidate,
                            &mut ordered,
                            InstData {
                                op: fop,
                                args: vec![raw_in, one_f64],
                                result: None,
                                eff: Effects::PURE,
                                mem: AliasClass::None,
                                frame: None,
                                pc: original.pc,
                            },
                            TypeSet::FLOAT,
                            Rep::RawF64,
                        )
                    };
                    let data = &mut candidate.insts[inst_id.index()];
                    data.op = Opcode::AllocFloat;
                    data.args = vec![raw_out];
                    data.eff = Effects::ALLOCATES;
                    data.mem = AliasClass::None;
                    data.frame = None;
                    candidate.values[result.index()].ty = TypeSet::FLOAT;
                    candidate.values[result.index()].rep = Rep::Tagged;
                    ordered.push(inst_id);
                    stats.lifted_arithmetic += 1;
                }
                FloatOp::Add | FloatOp::Sub | FloatOp::Mul | FloatOp::Div | FloatOp::Compare(_) => {
                    if original.args.len() != 2 {
                        ordered.push(inst_id);
                        continue;
                    }
                    let lhs = original.args[0];
                    let rhs = original.args[1];
                    let lhs_const_fix = exact_f64_const_fixnum(&candidate, lhs).is_some();
                    let rhs_const_fix = exact_f64_const_fixnum(&candidate, rhs).is_some();
                    // Never lift two fixnums into float arithmetic (GNU Emacs
                    // returns a fixnum when both operands are fixnums!).
                    if lhs_const_fix && rhs_const_fix {
                        ordered.push(inst_id);
                        continue;
                    }
                    let lhs_can_float = !candidate.values
                        [candidate.resolve(lhs).unwrap_or(lhs).index()]
                    .ty
                    .meet(TypeSet::FLOAT)
                    .is_bottom();
                    let rhs_can_float = !candidate.values
                        [candidate.resolve(rhs).unwrap_or(rhs).index()]
                    .ty
                    .meet(TypeSet::FLOAT)
                    .is_bottom();
                    if (!lhs_const_fix && !lhs_can_float) || (!rhs_const_fix && !rhs_can_float) {
                        ordered.push(inst_id);
                        continue;
                    }
                    // Preserve RHS-before-LHS guard order; at least one operand
                    // is checked as Float so result type is 100% Float in GNU.
                    let rhs_raw = if rhs_const_fix {
                        fixnum_const_to_f64(&mut candidate, &mut ordered, rhs, original.pc)
                    } else {
                        let c = ensure_float_checked(
                            &mut candidate,
                            &mut ordered,
                            rhs,
                            &original,
                            &mut stats,
                        );
                        load_f64_from_checked(&mut candidate, &mut ordered, c, original.pc)
                    };
                    let lhs_raw = if lhs_const_fix {
                        fixnum_const_to_f64(&mut candidate, &mut ordered, lhs, original.pc)
                    } else {
                        let c = ensure_float_checked(
                            &mut candidate,
                            &mut ordered,
                            lhs,
                            &original,
                            &mut stats,
                        );
                        load_f64_from_checked(&mut candidate, &mut ordered, c, original.pc)
                    };
                    if let FloatOp::Compare(cmp) = kind {
                        match candidate.values[result.index()].rep {
                            Rep::Bool => {
                                let data = &mut candidate.insts[inst_id.index()];
                                data.op = Opcode::F64Cmp(cmp);
                                data.args = vec![lhs_raw, rhs_raw];
                                data.eff = Effects::PURE;
                                data.mem = AliasClass::None;
                                data.frame = None;
                            }
                            Rep::Tagged => {
                                let flag = push_inst(
                                    &mut candidate,
                                    &mut ordered,
                                    InstData {
                                        op: Opcode::F64Cmp(cmp),
                                        args: vec![lhs_raw, rhs_raw],
                                        result: None,
                                        eff: Effects::PURE,
                                        mem: AliasClass::None,
                                        frame: None,
                                        pc: original.pc,
                                    },
                                    TypeSet::BOOLEAN,
                                    Rep::Bool,
                                );
                                let data = &mut candidate.insts[inst_id.index()];
                                data.op = Opcode::BoolToLisp;
                                data.args = vec![flag];
                                data.eff = Effects::PURE;
                                data.mem = AliasClass::None;
                                data.frame = None;
                                candidate.values[result.index()].ty = TypeSet::BOOLEAN;
                            }
                            _ => {
                                ordered.push(inst_id);
                                continue;
                            }
                        }
                        ordered.push(inst_id);
                        stats.lifted_comparisons += 1;
                    } else {
                        let fop = match kind {
                            FloatOp::Add => Opcode::F64Add,
                            FloatOp::Sub => Opcode::F64Sub,
                            FloatOp::Mul => Opcode::F64Mul,
                            FloatOp::Div => Opcode::F64Div,
                            _ => unreachable!(),
                        };
                        let raw_out = push_inst(
                            &mut candidate,
                            &mut ordered,
                            InstData {
                                op: fop,
                                args: vec![lhs_raw, rhs_raw],
                                result: None,
                                eff: Effects::PURE,
                                mem: AliasClass::None,
                                frame: None,
                                pc: original.pc,
                            },
                            TypeSet::FLOAT,
                            Rep::RawF64,
                        );
                        let data = &mut candidate.insts[inst_id.index()];
                        data.op = Opcode::AllocFloat;
                        data.args = vec![raw_out];
                        data.eff = Effects::ALLOCATES;
                        data.mem = AliasClass::None;
                        data.frame = None;
                        candidate.values[result.index()].ty = TypeSet::FLOAT;
                        candidate.values[result.index()].rep = Rep::Tagged;
                        ordered.push(inst_id);
                        stats.lifted_arithmetic += 1;
                    }
                }
            }
        }
        candidate.blocks[b_idx].insts = ordered;
    }
    candidate.consts = consts_vec.into_boxed_slice();
    candidate.verify()?;
    *func = candidate;
    Ok(stats)
}

/// Resolve a value through `ValueDef::Alias` and pure `Opcode::Refine` chains.
fn strip_refines(func: &Func, mut val: Value) -> Value {
    for _ in 0..=func.values.len() {
        let Some(r) = func.resolve(val) else {
            return val;
        };
        val = r;
        let ValueDef::Inst(id) = func.values[val.index()].def else {
            return val;
        };
        if matches!(func.insts[id.index()].op, Opcode::Refine(_)) {
            val = func.insts[id.index()].args[0];
        } else {
            return val;
        }
    }
    val
}

/// If `val` (stripping `Refine`/`Alias`) is defined by `AllocFloat(raw)`, return `raw`.
/// Check that an `AllocFloat` value `af_val` has NO escaping uses that could
/// observe its `FloatObj` identity independently of the promoted phi:
///  - All instruction uses (transitively through `Refine` / `CheckType(FLOAT)`)
///    must be pure extractions (`LoadF64`, `UnboxF64`, `Refine`, `CheckType(FLOAT)`).
///  - No terminator (`Return`, `Branch`, `Switch`) may directly consume it.
///  - Among CFG edge args, it may feed AT MOST ONE distinct `(target, param)`
///    destination, and that `param` MUST be in `cand_phis`.
///
/// If an `AllocFloat` also escapes into e.g. `(aset v i acc)` or feeds two
/// distinct phis (`(setq a (+ x 1.0) b a)`), promoting the phi would allocate
/// a second `FloatObj` on return/deopt and break GNU `eq` identity (`B1`).
fn alloc_float_has_only_pure_and_single_phi_uses(
    func: &Func,
    af_val: Value,
    cand_phis: &HashSet<Value>,
) -> bool {
    let mut views: HashSet<Value> = HashSet::new();
    views.insert(af_val);
    loop {
        let mut changed = false;
        for block in &func.blocks {
            for &inst_id in &block.insts {
                let inst = &func.insts[inst_id.index()];
                let Some(res) = inst.result else { continue };
                if inst.args.len() != 1 {
                    continue;
                }
                let a = func.resolve(inst.args[0]).unwrap_or(inst.args[0]);
                if !views.contains(&a) {
                    continue;
                }
                if matches!(inst.op, Opcode::Refine(_))
                    || matches!(inst.op, Opcode::CheckType(ts) if ts == TypeSet::FLOAT)
                {
                    if views.insert(res) {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut single_dest: Option<(Block, Value)> = None;
    for block in &func.blocks {
        for &inst_id in &block.insts {
            let inst = &func.insts[inst_id.index()];
            for &arg in &inst.args {
                let r = func.resolve(arg).unwrap_or(arg);
                if !views.contains(&r) {
                    continue;
                }
                let allowed = matches!(
                    inst.op,
                    Opcode::LoadF64 | Opcode::UnboxF64 | Opcode::Refine(_)
                ) || matches!(inst.op, Opcode::CheckType(ts) if ts == TypeSet::FLOAT);
                if !allowed {
                    return false;
                }
            }
        }
        match &block.term {
            Term::Return(v) | Term::Branch { flag: v, .. } => {
                let r = func.resolve(*v).unwrap_or(*v);
                if views.contains(&r) {
                    return false;
                }
            }
            Term::Switch { value, table, .. } => {
                for v in [*value, *table] {
                    let r = func.resolve(v).unwrap_or(v);
                    if views.contains(&r) {
                        return false;
                    }
                }
            }
            Term::Jump(_) | Term::Unreachable | Term::Deopt { .. } => {}
        }
        for edge in block.term.edges() {
            let target_params = &func.blocks[edge.target.index()].params;
            for (&param, &arg) in target_params.iter().zip(&edge.args) {
                let r = func.resolve(arg).unwrap_or(arg);
                if !views.contains(&r) {
                    continue;
                }
                if !cand_phis.contains(&param) {
                    return false;
                }
                let dest = (edge.target, param);
                match single_dest {
                    None => single_dest = Some(dest),
                    Some(prev) if prev == dest => {}
                    Some(_) => return false,
                }
            }
        }
    }
    true
}

fn alloc_float_source(func: &Func, val: Value) -> Option<Value> {
    let base = strip_refines(func, val);
    let ValueDef::Inst(id) = func.values[base.index()].def else {
        return None;
    };
    if func.insts[id.index()].op == Opcode::AllocFloat {
        Some(func.insts[id.index()].args[0])
    } else {
        None
    }
}

/// Cancel `LoadF64(AllocFloat(raw))` / `UnboxF64(AllocFloat(raw))`, elide
/// redundant `CheckType(FLOAT)`, promote closed float-accumulator phis to
/// `Rep::RawF64`, and sink dead / frame-only `AllocFloat`s into zero-alloc
/// `Refine(FLOAT): Rep::RawF64` (spilled lazily via `UnboxedF64SpillSlot` on
/// cold deopt). Transactional: verifies before committing.
pub(crate) fn unbox_floats(func: &mut Func) -> Result<FloatUnboxStats, VerifyError> {
    func.verify()?;
    let mut candidate = func.clone();
    let mut stats = FloatUnboxStats::default();

    // Pass 1: elide redundant CheckType(FLOAT) and cancel LoadF64/UnboxF64 of AllocFloat.
    for b_idx in 0..candidate.blocks.len() {
        let insts = candidate.blocks[b_idx].insts.clone();
        for inst_id in insts {
            let op = candidate.insts[inst_id.index()].op.clone();
            match op {
                Opcode::CheckType(ts) if ts == TypeSet::FLOAT => {
                    let arg = candidate.insts[inst_id.index()].args[0];
                    let resolved = candidate.resolve(arg).unwrap_or(arg);
                    if candidate.values[resolved.index()].rep == Rep::Tagged
                        && candidate.values[resolved.index()]
                            .ty
                            .is_subset(TypeSet::FLOAT)
                    {
                        let d = &mut candidate.insts[inst_id.index()];
                        d.op = Opcode::Refine(TypeSet::FLOAT);
                        d.eff = Effects::PURE;
                        d.mem = AliasClass::None;
                        d.frame = None;
                        stats.elided_checks += 1;
                    }
                }
                Opcode::LoadF64 | Opcode::UnboxF64 => {
                    let arg = candidate.insts[inst_id.index()].args[0];
                    if let Some(raw) = alloc_float_source(&candidate, arg) {
                        let d = &mut candidate.insts[inst_id.index()];
                        d.op = Opcode::Refine(TypeSet::FLOAT);
                        d.args = vec![raw];
                        d.eff = Effects::PURE;
                        d.mem = AliasClass::None;
                        d.frame = None;
                        stats.cancelled_loads += 1;
                    }
                }
                _ => {}
            }
        }
    }

    // Pass 2: promote closed float-loop phis to `Rep::RawF64`.
    // Collect incoming edge args per block param.
    let mut incoming: HashMap<Value, Vec<(Block, usize, Value)>> = HashMap::new();
    for (src_idx, block) in candidate.blocks.iter().enumerate() {
        for (edge_idx, edge) in block.term.edges().into_iter().enumerate() {
            let target_params = &candidate.blocks[edge.target.index()].params;
            for (&param, &arg) in target_params.iter().zip(&edge.args) {
                incoming
                    .entry(param)
                    .or_default()
                    .push((Block(src_idx as u32), edge_idx, arg));
            }
        }
    }

    // Candidate phis: non-entry block params with Rep::Tagged and at least one
    // incoming edge from an AllocFloat.
    let mut cand_phis: HashSet<Value> = HashSet::new();
    for (b_idx, block) in candidate.blocks.iter().enumerate() {
        if Block(b_idx as u32) == candidate.entry {
            continue;
        }
        for &param in &block.params {
            if candidate.values[param.index()].rep != Rep::Tagged {
                continue;
            }
            let Some(edges) = incoming.get(&param) else {
                continue;
            };
            if edges
                .iter()
                .any(|&(_, _, arg)| alloc_float_source(&candidate, arg).is_some())
            {
                cand_phis.insert(param);
            }
        }
    }

    // Prune candidates until fixed point:
    //  - Every incoming edge must be either AllocFloat(_), another candidate phi,
    //    or a proven TypeSet::FLOAT tagged value (which we can unbox on entry edge).
    //  - Every non-frame use (looking through Refine/CheckType(FLOAT)) must be
    //    LoadF64, UnboxF64, an edge arg to a candidate phi, or Term::Return.
    loop {
        let mut to_remove: Vec<Value> = Vec::new();
        for &phi in &cand_phis {
            let mut ok = true;
            if let Some(edges) = incoming.get(&phi) {
                for &(_, _, arg) in edges {
                    let base = strip_refines(&candidate, arg);
                    if alloc_float_source(&candidate, arg).is_some() {
                        if !alloc_float_has_only_pure_and_single_phi_uses(
                            &candidate, base, &cand_phis,
                        ) {
                            ok = false;
                            break;
                        }
                        continue;
                    }
                    if cand_phis.contains(&base) {
                        continue;
                    }
                    let vd = &candidate.values[base.index()];
                    if vd.rep == Rep::RawF64
                        || (vd.rep == Rep::Tagged && vd.ty.is_subset(TypeSet::FLOAT))
                    {
                        continue;
                    }
                    ok = false;
                    break;
                }
            }
            if !ok {
                to_remove.push(phi);
            }
        }
        // Check all uses across instructions & terminators.
        for block in &candidate.blocks {
            for &inst_id in &block.insts {
                let inst = &candidate.insts[inst_id.index()];
                for &arg in &inst.args {
                    let base = strip_refines(&candidate, arg);
                    if !cand_phis.contains(&base) {
                        continue;
                    }
                    let allowed = matches!(
                        inst.op,
                        Opcode::LoadF64 | Opcode::UnboxF64 | Opcode::Refine(_)
                    ) || matches!(inst.op, Opcode::CheckType(ts) if ts == TypeSet::FLOAT);
                    if !allowed {
                        to_remove.push(base);
                    }
                }
            }
            match &block.term {
                Term::Return(_) => {
                    // Allowed: we will insert terminal `AllocFloat(phi)` right
                    // before `Term::Return` (which `ssa_compiler` fuses into
                    // zero-alloc `NmjitLoopExit::ReturnedF64`).
                }
                Term::Branch { flag, .. } => {
                    let base = strip_refines(&candidate, *flag);
                    if cand_phis.contains(&base) {
                        to_remove.push(base);
                    }
                }
                Term::Switch { value, table, .. } => {
                    for v in [*value, *table] {
                        let base = strip_refines(&candidate, v);
                        if cand_phis.contains(&base) {
                            to_remove.push(base);
                        }
                    }
                }
                Term::Jump(_) | Term::Unreachable | Term::Deopt { .. } => {}
            }
            for edge in block.term.edges() {
                let target_params = &candidate.blocks[edge.target.index()].params;
                for (&param, &arg) in target_params.iter().zip(&edge.args) {
                    let base = strip_refines(&candidate, arg);
                    if cand_phis.contains(&base) && !cand_phis.contains(&param) {
                        to_remove.push(base);
                    }
                }
            }
        }
        // Also prune any candidate phi that has a CheckType(FLOAT) view whose
        // result is used by an unsupported instruction.
        for block in &candidate.blocks {
            for &inst_id in &block.insts {
                let inst = &candidate.insts[inst_id.index()];
                if matches!(inst.op, Opcode::CheckType(ts) if ts == TypeSet::FLOAT) {
                    let base = strip_refines(&candidate, inst.args[0]);
                    if cand_phis.contains(&base)
                        && let Some(res) = inst.result
                    {
                        // Check if res is used by anything other than LoadF64/UnboxF64/Refine/edge-to-cand/Return.
                        let mut bad = false;
                        for b2 in &candidate.blocks {
                            for &i2 in &b2.insts {
                                let d2 = &candidate.insts[i2.index()];
                                if d2.args.iter().any(|&a| strip_refines(&candidate, a) == res)
                                    && !matches!(
                                        d2.op,
                                        Opcode::LoadF64 | Opcode::UnboxF64 | Opcode::Refine(_)
                                    )
                                {
                                    bad = true;
                                }
                            }
                            for edge in b2.term.edges() {
                                let tp = &candidate.blocks[edge.target.index()].params;
                                for (&p2, &a2) in tp.iter().zip(&edge.args) {
                                    if strip_refines(&candidate, a2) == res
                                        && !cand_phis.contains(&p2)
                                    {
                                        bad = true;
                                    }
                                }
                            }
                        }
                        if bad {
                            to_remove.push(base);
                        }
                    }
                }
            }
        }
        if to_remove.is_empty() {
            break;
        }
        let mut changed = false;
        for v in to_remove {
            if cand_phis.remove(&v) {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    if !cand_phis.is_empty() {
        // B2: Identify promoted phis that can inherit an existing `Rep::Tagged`
        // float from an entry/const edge (directly or transitively via another
        // promoted phi). Each such phi gets a companion `Rep::Tagged` phi
        // `phi_orig` carrying the original `FloatObj` on tagged edges and
        // `Value::NIL` on fresh `AllocFloat` edges, preserving exact GNU `eq`
        // identity on zero-trip returns and pre-reassignment deopts with ZERO
        // in-loop float allocations.
        let mut needs_orig: HashSet<Value> = HashSet::new();
        for &phi in &cand_phis {
            if let Some(edges) = incoming.get(&phi) {
                for &(_, _, arg) in edges {
                    let base = strip_refines(&candidate, arg);
                    if alloc_float_source(&candidate, arg).is_none()
                        && !cand_phis.contains(&base)
                        && candidate.values[base.index()].rep == Rep::Tagged
                    {
                        needs_orig.insert(phi);
                    }
                }
            }
        }
        loop {
            let mut added = false;
            for &phi in &cand_phis {
                if needs_orig.contains(&phi) {
                    continue;
                }
                if let Some(edges) = incoming.get(&phi) {
                    for &(_, _, arg) in edges {
                        let base = strip_refines(&candidate, arg);
                        if needs_orig.contains(&base) {
                            needs_orig.insert(phi);
                            added = true;
                            break;
                        }
                    }
                }
            }
            if !added {
                break;
            }
        }

        // If any promoted phi needs a companion tagged phi, materialize one
        // `Const(nil)` at the top of the entry block (immediate, pointer-free)
        // and append one `Rep::Tagged` companion param per `phi` in `needs_orig`.
        let mut phi_orig_map: HashMap<Value, Value> = HashMap::new();
        let mut block_orig_pairs: HashMap<Block, Vec<(Value, Value)>> = HashMap::new();
        let mut entry_nil_val: Option<Value> = None;
        if !needs_orig.is_empty() {
            let nil_bits = ValueBits(LispValue::NIL.bits() as u64);
            let nil_const_idx = if let Some(idx) = candidate
                .consts
                .iter()
                .enumerate()
                .skip(candidate.dynamic_prefix)
                .find_map(|(i, b)| (*b == nil_bits).then_some(i as u32))
            {
                idx
            } else {
                let mut vec = candidate.consts.to_vec();
                let idx = vec.len() as u32;
                vec.push(nil_bits);
                candidate.consts = vec.into_boxed_slice();
                idx
            };
            let entry_b = candidate.entry;
            let entry_pc = candidate.blocks[entry_b.index()].pc;
            let nil_inst_id = Inst(candidate.insts.len() as u32);
            let nil_v = Value(candidate.values.len() as u32);
            candidate.values.push(ValueData {
                def: ValueDef::Inst(nil_inst_id),
                ty: TypeSet::NIL,
                rep: Rep::Tagged,
            });
            candidate.insts.push(InstData {
                op: Opcode::Const(nil_const_idx),
                args: Vec::new(),
                result: Some(nil_v),
                eff: Effects::PURE,
                mem: AliasClass::None,
                frame: None,
                pc: entry_pc,
            });
            let insert_pos = candidate.blocks[entry_b.index()]
                .insts
                .iter()
                .take_while(|&&id| {
                    matches!(
                        candidate.insts[id.index()].op,
                        Opcode::Arg(_) | Opcode::OsrSlot(_)
                    )
                })
                .count();
            candidate.blocks[entry_b.index()]
                .insts
                .insert(insert_pos, nil_inst_id);
            entry_nil_val = Some(nil_v);

            for b_idx in 0..candidate.blocks.len() {
                let params_snapshot = candidate.blocks[b_idx].params.clone();
                let mut pairs = Vec::new();
                for &phi in &params_snapshot {
                    if !needs_orig.contains(&phi) {
                        continue;
                    }
                    let param_idx = candidate.blocks[b_idx].params.len() as u32;
                    let orig_v = Value(candidate.values.len() as u32);
                    candidate.values.push(ValueData {
                        def: ValueDef::Param {
                            block: Block(b_idx as u32),
                            index: param_idx,
                        },
                        ty: TypeSet::FLOAT.join(TypeSet::NIL),
                        rep: Rep::Tagged,
                    });
                    candidate.blocks[b_idx].params.push(orig_v);
                    phi_orig_map.insert(phi, orig_v);
                    pairs.push((phi, orig_v));
                }
                if !pairs.is_empty() {
                    block_orig_pairs.insert(Block(b_idx as u32), pairs);
                }
            }
        }

        // 2a. Update promoted phi value types/reps.
        for &phi in &cand_phis {
            candidate.values[phi.index()].ty = TypeSet::FLOAT;
            candidate.values[phi.index()].rep = Rep::RawF64;
            stats.unboxed_phis += 1;
        }
        // 2b. Rewrite Refine / CheckType(FLOAT) / LoadF64 / UnboxF64 consuming promoted phis,
        // propagating any companion `phi_orig` mapping to `raw_views` so both
        // `Term::Return` and mid-loop `FrameState` deopts preserve original identity.
        let mut raw_views: HashSet<Value> = cand_phis.clone();
        let mut raw_view_orig: HashMap<Value, Value> = phi_orig_map.clone();
        loop {
            let mut changed = false;
            for b_idx in 0..candidate.blocks.len() {
                let insts = candidate.blocks[b_idx].insts.clone();
                for inst_id in insts {
                    let inst = candidate.insts[inst_id.index()].clone();
                    let Some(res) = inst.result else { continue };
                    if inst.args.len() != 1 {
                        continue;
                    }
                    let arg_r = candidate.resolve(inst.args[0]).unwrap_or(inst.args[0]);
                    if !raw_views.contains(&arg_r) {
                        continue;
                    }
                    let is_float_view = matches!(
                        inst.op,
                        Opcode::LoadF64 | Opcode::UnboxF64 | Opcode::Refine(_)
                    ) || matches!(inst.op, Opcode::CheckType(ts) if ts == TypeSet::FLOAT);
                    if is_float_view {
                        let d = &mut candidate.insts[inst_id.index()];
                        let need_rewrite = !matches!(d.op, Opcode::Refine(ts) if ts == TypeSet::FLOAT)
                            || candidate.values[res.index()].rep != Rep::RawF64;
                        if need_rewrite {
                            d.op = Opcode::Refine(TypeSet::FLOAT);
                            d.args = vec![arg_r];
                            d.eff = Effects::PURE;
                            d.mem = AliasClass::None;
                            d.frame = None;
                            candidate.values[res.index()].ty = TypeSet::FLOAT;
                            candidate.values[res.index()].rep = Rep::RawF64;
                            if raw_views.insert(res) {
                                changed = true;
                            }
                            if let Some(&orig) = raw_view_orig.get(&arg_r) {
                                raw_view_orig.insert(res, orig);
                            }
                            if matches!(inst.op, Opcode::LoadF64 | Opcode::UnboxF64) {
                                stats.cancelled_loads += 1;
                            }
                        }
                    }
                }
            }
            if !changed {
                break;
            }
        }
        for (&raw_v, &orig_v) in &raw_view_orig {
            candidate.raw_f64_orig_tagged.insert(raw_v, orig_v);
        }

        // 2c. Rewrite incoming edges to promoted phis so every arg has Rep::RawF64
        // (and append companion `phi_orig` args), and rewrite `Term::Return(phi)`
        // to preserve original tagged identity when `phi_orig != nil`.
        let orig_blocks_len = candidate.blocks.len();
        for b_idx in 0..orig_blocks_len {
            let pc = candidate.blocks[b_idx].pc;
            let mut extra_loads: Vec<Inst> = Vec::new();
            let mut new_term = candidate.blocks[b_idx].term.clone();
            let mut rewrite_edge = |edge: &mut Edge| {
                let target_params = candidate.blocks[edge.target.index()].params.clone();
                let orig_edge_len = edge.args.len();
                let mut orig_companion_args: HashMap<Value, Value> = HashMap::new();
                for (&param, arg) in target_params
                    .iter()
                    .take(orig_edge_len)
                    .zip(edge.args.iter_mut())
                {
                    if !cand_phis.contains(&param) {
                        continue;
                    }
                    let base = strip_refines(&candidate, *arg);
                    if let Some(raw) = alloc_float_source(&candidate, *arg) {
                        if let Some(nil_v) = entry_nil_val
                            && needs_orig.contains(&param)
                        {
                            orig_companion_args.insert(param, nil_v);
                        }
                        *arg = raw;
                    } else if raw_views.contains(&base)
                        || candidate.values[base.index()].rep == Rep::RawF64
                    {
                        if let Some(nil_v) = entry_nil_val
                            && needs_orig.contains(&param)
                        {
                            let companion = raw_view_orig.get(&base).copied().unwrap_or(nil_v);
                            orig_companion_args.insert(param, companion);
                        }
                        *arg = base;
                    } else {
                        // Entry float value (`Tagged`, `TypeSet::FLOAT`): carry
                        // exact tagged object in companion `phi_orig` and emit
                        // `LoadF64` for the `RawF64` phi on this entry edge.
                        if needs_orig.contains(&param) {
                            orig_companion_args.insert(param, base);
                        }
                        let loaded = push_inst(
                            &mut candidate,
                            &mut extra_loads,
                            InstData {
                                op: Opcode::LoadF64,
                                args: vec![base],
                                result: None,
                                eff: Effects::PURE,
                                mem: AliasClass::None,
                                frame: None,
                                pc,
                            },
                            TypeSet::FLOAT,
                            Rep::RawF64,
                        );
                        *arg = loaded;
                    }
                }
                if let Some(pairs) = block_orig_pairs.get(&edge.target) {
                    let nil_v = entry_nil_val.expect("entry nil const initialized");
                    for &(phi, _orig_param) in pairs {
                        let companion = orig_companion_args.get(&phi).copied().unwrap_or(nil_v);
                        edge.args.push(companion);
                    }
                }
            };
            match &mut new_term {
                Term::Jump(e) => rewrite_edge(e),
                Term::Branch {
                    if_true, if_false, ..
                } => {
                    rewrite_edge(if_true);
                    rewrite_edge(if_false);
                }
                Term::Return(ret_v) => {
                    let r = candidate.resolve(*ret_v).unwrap_or(*ret_v);
                    if raw_views.contains(&r) || candidate.values[r.index()].rep == Rep::RawF64 {
                        if let Some(&phi_orig) = raw_view_orig.get(&r) {
                            let ret_orig_blk = Block(candidate.blocks.len() as u32);
                            candidate.blocks.push(BlockData {
                                params: Vec::new(),
                                insts: Vec::new(),
                                term: Term::Return(phi_orig),
                                preds: vec![Block(b_idx as u32)],
                                pc,
                                loop_header: None,
                                cold: false,
                            });
                            if !candidate.entry_stacks.is_empty() {
                                candidate.entry_stacks.push(Box::new([]));
                            }
                            let ret_box_blk = Block(candidate.blocks.len() as u32);
                            let mut box_insts = Vec::new();
                            let boxed = push_inst(
                                &mut candidate,
                                &mut box_insts,
                                InstData {
                                    op: Opcode::AllocFloat,
                                    args: vec![r],
                                    result: None,
                                    eff: Effects::ALLOCATES,
                                    mem: AliasClass::None,
                                    frame: None,
                                    pc,
                                },
                                TypeSet::FLOAT,
                                Rep::Tagged,
                            );
                            candidate.blocks.push(BlockData {
                                params: Vec::new(),
                                insts: box_insts,
                                term: Term::Return(boxed),
                                preds: vec![Block(b_idx as u32)],
                                pc,
                                loop_header: None,
                                cold: false,
                            });
                            if !candidate.entry_stacks.is_empty() {
                                candidate.entry_stacks.push(Box::new([]));
                            }
                            new_term = Term::Branch {
                                flag: phi_orig,
                                if_true: Edge {
                                    target: ret_orig_blk,
                                    args: Vec::new(),
                                },
                                if_false: Edge {
                                    target: ret_box_blk,
                                    args: Vec::new(),
                                },
                            };
                        } else {
                            let boxed = push_inst(
                                &mut candidate,
                                &mut extra_loads,
                                InstData {
                                    op: Opcode::AllocFloat,
                                    args: vec![r],
                                    result: None,
                                    eff: Effects::ALLOCATES,
                                    mem: AliasClass::None,
                                    frame: None,
                                    pc,
                                },
                                TypeSet::FLOAT,
                                Rep::Tagged,
                            );
                            *ret_v = boxed;
                        }
                    }
                }
                Term::Switch { cases, default, .. } => {
                    for c in cases {
                        rewrite_edge(&mut c.edge);
                    }
                    rewrite_edge(default);
                }
                Term::Unreachable | Term::Deopt { .. } => {}
            }
            candidate.blocks[b_idx].insts.extend(extra_loads);
            candidate.blocks[b_idx].term = new_term;
        }
    }

    // Pass 3: sink dead / frame-only `AllocFloat(raw)` to zero-alloc
    // `Refine(FLOAT): Rep::RawF64` (preserving terminal `AllocFloat + Return`
    // so `ssa_compiler` fuses it into `NmjitLoopExit::ReturnedF64`).
    loop {
        let mut non_frame_uses = vec![0usize; candidate.values.len()];
        for block in &candidate.blocks {
            for &inst_id in &block.insts {
                for &arg in &candidate.insts[inst_id.index()].args {
                    if let Some(r) = candidate.resolve(arg) {
                        non_frame_uses[r.index()] += 1;
                    }
                }
            }
            match &block.term {
                Term::Return(v) => {
                    if let Some(r) = candidate.resolve(*v) {
                        non_frame_uses[r.index()] += 1;
                    }
                }
                Term::Branch { flag, .. } => {
                    if let Some(r) = candidate.resolve(*flag) {
                        non_frame_uses[r.index()] += 1;
                    }
                }
                Term::Switch { value, table, .. } => {
                    for v in [*value, *table] {
                        if let Some(r) = candidate.resolve(v) {
                            non_frame_uses[r.index()] += 1;
                        }
                    }
                }
                Term::Jump(_) | Term::Unreachable | Term::Deopt { .. } => {}
            }
            for edge in block.term.edges() {
                for &arg in &edge.args {
                    if let Some(r) = candidate.resolve(arg) {
                        non_frame_uses[r.index()] += 1;
                    }
                }
            }
        }
        let mut changed = false;
        for b_idx in 0..candidate.blocks.len() {
            let insts = candidate.blocks[b_idx].insts.clone();
            for inst_id in insts {
                let inst = candidate.insts[inst_id.index()].clone();
                let Some(res) = inst.result else { continue };
                if non_frame_uses[res.index()] != 0 {
                    continue;
                }
                if inst.op == Opcode::AllocFloat {
                    let raw = inst.args[0];
                    let d = &mut candidate.insts[inst_id.index()];
                    d.op = Opcode::Refine(TypeSet::FLOAT);
                    d.args = vec![raw];
                    d.eff = Effects::PURE;
                    d.mem = AliasClass::None;
                    d.frame = None;
                    candidate.values[res.index()].ty = TypeSet::FLOAT;
                    candidate.values[res.index()].rep = Rep::RawF64;
                    stats.elided_allocs += 1;
                    changed = true;
                } else if matches!(inst.op, Opcode::Refine(_))
                    && candidate.values[res.index()].rep != Rep::RawF64
                    && let Some(raw) = alloc_float_source(&candidate, inst.args[0])
                {
                    let d = &mut candidate.insts[inst_id.index()];
                    d.op = Opcode::Refine(TypeSet::FLOAT);
                    d.args = vec![raw];
                    d.eff = Effects::PURE;
                    d.mem = AliasClass::None;
                    d.frame = None;
                    candidate.values[res.index()].ty = TypeSet::FLOAT;
                    candidate.values[res.index()].rep = Rep::RawF64;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    candidate.verify()?;
    *func = candidate;
    Ok(stats)
}
