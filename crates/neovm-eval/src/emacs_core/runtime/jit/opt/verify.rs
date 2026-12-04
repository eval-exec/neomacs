//! Structural, dominance and representation checks for owned global SSA.
//!
//! Threading: the verifier only borrows compiler data. It never dereferences
//! opaque Lisp bits, mutates the source, or reads mutator-local runtime state.

use std::collections::HashSet;
use std::fmt;

use super::ir::*;
use super::mem::Effects;
use super::types::TypeSet;

/// A structural compiler error; threading: owned diagnostics, no Lisp values.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum VerifyError {
    InvalidEntry(Block),
    InvalidBlock(Block),
    InvalidInst(Inst),
    DuplicateInst(Inst),
    DetachedInst(Inst),
    InvalidValue(Value),
    AliasCycle(Value),
    BadDefinition(Value),
    BadParam(Block, Value),
    BadPredecessors(Block),
    EdgeArity(Block, Block),
    NonDominating {
        value: Value,
        block: Block,
        inst: Option<Inst>,
    },
    MissingFrame(Inst),
    InvalidFrame(FrameId),
    FrameCycle(FrameId),
    MissingGuardEffect(Inst),
    RepMismatch {
        inst: Option<Inst>,
        value: Value,
    },
    TypeMismatch(Value),
    OperandArity(Inst),
    ConstantIndex(Inst),
    ArgumentIndex(Inst),
    OsrShape,
    SourceState(u32),
    PublishedNonTagged(Value),
    Sink(super::sink_recipes::SinkVerifyError),
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid opt IR: {self:?}")
    }
}
impl std::error::Error for VerifyError {}

impl Func {
    #[doc(hidden)]
    pub fn verify(&self) -> Result<(), VerifyError> {
        verify(self)
    }
}

/// Native proof bundle anchored to the WHOLE final immutable Func. The child
/// Sink proof itself borrows its table; this enclosing capability retains the
/// ordinary CFG/SSA/frame/source graph borrow for the complete emission scope.
/// Private construction occurs only after every ordinary and child check.
/// Threading: invocation-owned immutable compiler borrows; no Lisp dereference,
/// publication cache, identity hash, pointer token, TLS or runtime structure.
pub(crate) struct VerifiedForNative<'a> {
    func: &'a Func,
    arrays: Option<super::passes::array_reads::VerifiedArrayReads>,
    sink: Option<super::sink_recipes::VerifiedSinkRecipes<'a>>,
}

impl<'a> VerifiedForNative<'a> {
    #[doc(hidden)]
    pub fn func(&self) -> &'a Func {
        self.func
    }
    #[doc(hidden)]
    pub fn arrays(&self) -> Option<&super::passes::array_reads::VerifiedArrayReads> {
        self.arrays.as_ref()
    }
    #[doc(hidden)]
    pub fn sink(&self) -> Option<&super::sink_recipes::VerifiedSinkRecipes<'a>> {
        self.sink.as_ref()
    }
}

pub(crate) fn verify(func: &Func) -> Result<(), VerifyError> {
    verify_for_native(func).map(|_| ())
}

/// Run ONE complete ordinary + independent validation, retaining its actual
/// child results instead of reconstructing them in native lowering. There is
/// no prevalidated/skip flag: any malformed graph/table follows the same full
/// error path used by Func::verify. Mutations require dropping this capability.
pub(crate) fn verify_for_native(func: &Func) -> Result<VerifiedForNative<'_>, VerifyError> {
    #[cfg(test)]
    super::native_verify_observer::entered(super::native_verify_observer::Checker::Ordinary);
    let mut has_sink = super::sink_shape::has_metadata(func);
    let get_block = |block: Block| {
        func.blocks
            .get(block.index())
            .ok_or(VerifyError::InvalidBlock(block))
    };
    get_block(func.entry).map_err(|_| VerifyError::InvalidEntry(func.entry))?;
    let mut actual_preds = vec![Vec::new(); func.blocks.len()];
    let mut positions = vec![None; func.insts.len()];
    for (index, data) in func.blocks.iter().enumerate() {
        let block = Block(index as u32);
        for (param_index, &param) in data.params.iter().enumerate() {
            let value = func
                .values
                .get(param.index())
                .ok_or(VerifyError::InvalidValue(param))?;
            if value.def
                != (ValueDef::Param {
                    block,
                    index: param_index as u32,
                })
            {
                return Err(VerifyError::BadParam(block, param));
            }
        }
        for (position, &inst) in data.insts.iter().enumerate() {
            let instruction = func
                .insts
                .get(inst.index())
                .ok_or(VerifyError::InvalidInst(inst))?;
            if let Some(result) = instruction.result {
                if func
                    .values
                    .get(result.index())
                    .ok_or(VerifyError::InvalidValue(result))?
                    .def
                    != ValueDef::Inst(inst)
                {
                    return Err(VerifyError::BadDefinition(result));
                }
            }
            let owner = positions
                .get_mut(inst.index())
                .ok_or(VerifyError::InvalidInst(inst))?;
            if owner.replace((block, position)).is_some() {
                return Err(VerifyError::DuplicateInst(inst));
            }
        }
        for edge in data.term.edges() {
            let target = get_block(edge.target)?;
            if target.params.len() != edge.args.len() {
                return Err(VerifyError::EdgeArity(block, edge.target));
            }
            actual_preds[edge.target.index()].push(block);
        }
    }
    for (index, (data, actual)) in func.blocks.iter().zip(&mut actual_preds).enumerate() {
        actual.sort_unstable();
        actual.dedup();
        let mut declared = data.preds.clone();
        declared.sort_unstable();
        declared.dedup();
        if &declared != actual {
            return Err(VerifyError::BadPredecessors(Block(index as u32)));
        }
    }
    for (index, position) in positions.iter().enumerate() {
        if position.is_none() {
            return Err(VerifyError::DetachedInst(Inst(index as u32)));
        }
    }
    for (index, value) in func.values.iter().enumerate() {
        let id = Value(index as u32);
        match value.def {
            ValueDef::Param { block, index } => {
                if get_block(block)?.params.get(index as usize) != Some(&id) {
                    return Err(VerifyError::BadDefinition(id));
                }
            }
            ValueDef::Inst(inst) => {
                if func
                    .insts
                    .get(inst.index())
                    .ok_or(VerifyError::InvalidInst(inst))?
                    .result
                    != Some(id)
                {
                    return Err(VerifyError::BadDefinition(id));
                }
            }
            ValueDef::Alias(other) => {
                func.values
                    .get(other.index())
                    .ok_or(VerifyError::InvalidValue(other))?;
                if func.resolve(id).is_none() {
                    return Err(VerifyError::AliasCycle(id));
                }
            }
        }
        has_sink |= value.rep == Rep::RawWord;
        validate_value_type(func, id, value)?;
    }
    // Parent chains form an immutable compile-local graph. Validate each frame
    // once, including shared tails, rather than allocate a set per frame and
    // repeatedly revisit all ancestors of every child.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FrameVisit {
        Unseen,
        Visiting,
        Done,
    }
    let mut frame_visits = vec![FrameVisit::Unseen; func.frames.len()];
    let mut frame_path = Vec::new();
    for index in 0..func.frames.len() {
        let mut current = Some(FrameId(index as u32));
        while let Some(id) = current {
            let state = func
                .frames
                .get(id.index())
                .ok_or(VerifyError::InvalidFrame(id))?;
            match frame_visits[id.index()] {
                FrameVisit::Done => break,
                FrameVisit::Visiting => return Err(VerifyError::FrameCycle(id)),
                FrameVisit::Unseen => frame_visits[id.index()] = FrameVisit::Visiting,
            }
            frame_path.push(id);
            for &value in &state.stack {
                func.values
                    .get(value.index())
                    .ok_or(VerifyError::InvalidValue(value))?;
            }
            current = state.parent;
        }
        for id in frame_path.drain(..) {
            frame_visits[id.index()] = FrameVisit::Done;
        }
    }
    let dominance = Dominance::new(func, &actual_preds);
    let check_use = |value, block, position, inst| {
        check_dominance(func, &positions, &dominance, value, block, position, inst)
    };
    let check_frame = |frame: FrameId, block, position, inst| -> Result<(), VerifyError> {
        let mut current = Some(frame);
        while let Some(frame) = current {
            let data = func
                .frames
                .get(frame.index())
                .ok_or(VerifyError::InvalidFrame(frame))?;
            for &value in &data.stack {
                check_use(value, block, position, inst)?;
            }
            current = data.parent;
        }
        Ok(())
    };
    for (index, block_data) in func.blocks.iter().enumerate() {
        let block = Block(index as u32);
        for (position, &inst) in block_data.insts.iter().enumerate() {
            let data = &func.insts[inst.index()];
            has_sink |= matches!(data.op, Opcode::Sink(_));
            for &arg in &data.args {
                check_use(arg, block, position, Some(inst))?;
            }
            if data.op.requires_frame(data.eff) && data.frame.is_none() {
                return Err(VerifyError::MissingFrame(inst));
            }
            if data.op.is_guard() && !data.eff.contains(Effects::MAY_DEOPT) {
                return Err(VerifyError::MissingGuardEffect(inst));
            }
            if let Some(frame) = data.frame {
                check_frame(frame, block, position, Some(inst))?;
            }
            validate_inst(func, inst, data)?;
        }
        let position = block_data.insts.len();
        match &block_data.term {
            Term::Branch { flag, .. } => {
                check_use(*flag, block, position, None)?;
                let rep = func.values[func
                    .resolve(*flag)
                    .ok_or(VerifyError::AliasCycle(*flag))?
                    .index()]
                .rep;
                if !matches!(rep, Rep::Bool | Rep::Tagged | Rep::TaggedFix) {
                    return Err(VerifyError::RepMismatch {
                        inst: None,
                        value: *flag,
                    });
                }
            }
            Term::Switch {
                value,
                table,
                cases,
                ..
            } => {
                let mut keys = HashSet::new();
                if cases.iter().any(|case| !keys.insert(case.key)) {
                    return Err(VerifyError::SourceState(block_data.pc));
                }
                for &value in [value, table] {
                    check_use(value, block, position, None)?;
                    require_tagged(func, value, None)?;
                }
            }
            Term::Return(value) => {
                check_use(*value, block, position, None)?;
                require_tagged(func, *value, None)?;
            }
            Term::Deopt(frame) => check_frame(*frame, block, position, None)?,
            Term::Jump(_) | Term::Unreachable => {}
        }
        for edge in block_data.term.edges() {
            for (&arg, &param) in edge
                .args
                .iter()
                .zip(&func.blocks[edge.target.index()].params)
            {
                check_use(arg, block, position, None)?;
                let arg_data = &func.values[func
                    .resolve(arg)
                    .ok_or(VerifyError::AliasCycle(arg))?
                    .index()];
                let param_data = &func.values[param.index()];
                if arg_data.rep != param_data.rep
                    && !(arg_data.rep.is_tagged() && param_data.rep.is_tagged())
                {
                    return Err(VerifyError::RepMismatch {
                        inst: None,
                        value: arg,
                    });
                }
                if !arg_data.ty.is_subset(param_data.ty) {
                    return Err(VerifyError::TypeMismatch(arg));
                }
            }
        }
    }
    if !func.entry_stacks.is_empty() {
        if func.entry_stacks.len() != func.blocks.len() {
            return Err(VerifyError::SourceState(0));
        }
        for (index, stack) in func.entry_stacks.iter().enumerate() {
            // Normal and OSR entries first seed the GNU stack with Arg or
            // OsrSlot instructions; those seeds are available at its first op.
            let block = Block(index as u32);
            let position = if block == func.entry {
                func.blocks[index]
                    .insts
                    .iter()
                    .take_while(|&&inst| {
                        matches!(
                            func.insts[inst.index()].op,
                            Opcode::Arg(_) | Opcode::OsrSlot(_)
                        )
                    })
                    .count()
            } else {
                0
            };
            for &value in stack {
                check_use(value, block, position, None)?;
            }
        }
    }
    // Source pcs are visited in increasing order. Each block cursor therefore
    // scans its instruction list once while retaining the prefix semantics of
    // the original pre/post tests, even for malformed non-monotone pc metadata.
    // Threading: these positions are invocation-local verifier scratch.
    let mut source_positions = vec![(0, 0); func.blocks.len()];
    for (pc, source) in func.source_states.iter().enumerate() {
        if let Some(source) = source {
            let block = get_block(source.block)?;
            let (pre_position, post_position) = &mut source_positions[source.block.index()];
            while let Some(&inst) = block.insts.get(*pre_position) {
                let data = &func.insts[inst.index()];
                if data.pc >= pc as u32 && !matches!(data.op, Opcode::Arg(_) | Opcode::OsrSlot(_)) {
                    break;
                }
                *pre_position += 1;
            }
            while let Some(&inst) = block.insts.get(*post_position) {
                let data = &func.insts[inst.index()];
                if data.pc > pc as u32 && !matches!(data.op, Opcode::Arg(_) | Opcode::OsrSlot(_)) {
                    break;
                }
                *post_position += 1;
            }
            let frame = func
                .frames
                .get(source.frame.index())
                .ok_or(VerifyError::InvalidFrame(source.frame))?;
            // Pure fused regions replay the caller call-site state, which
            // deliberately differs from the callee's current operand stack.
            if frame.site.is_none() && frame.stack.as_ref() != source.pre.as_ref() {
                return Err(VerifyError::SourceState(pc as u32));
            }
            check_frame(source.frame, source.block, *pre_position, None)?;
            for &value in &source.pre {
                check_use(value, source.block, *pre_position, None)?;
            }
            for &value in &source.post {
                check_use(value, source.block, *post_position, None)?;
            }
        }
    }
    if let Some(osr) = &func.osr {
        let header = get_block(osr.header)?;
        if header.pc != osr.entry_pc
            || (!func.entry_stacks.is_empty()
                && func.entry_stacks[osr.header.index()].len() != osr.depth)
        {
            return Err(VerifyError::OsrShape);
        }
    }
    let arrays = if !func.array_reads.reads.is_empty() {
        // The sidecar validator borrows already validated ordinary SSA. It
        // never recursively calls Func::verify and returns owned capabilities.
        Some(
            super::passes::array_reads::verify_reads(func, &func.array_reads)
                .map_err(|error| VerifyError::InvalidInst(error.inst))?,
        )
    } else {
        None
    };
    let sink = if has_sink {
        // Ordinary ownership, use dominance and source cuts are established
        // first. This independent child borrows that graph without recursively
        // invoking Func::verify, and proves every provisional tuple/RawWord.
        Some(
            super::sink_recipes::verify_recipes(func, &func.sink_recipes)
                .map_err(VerifyError::Sink)?,
        )
    } else {
        None
    };
    Ok(VerifiedForNative { func, arrays, sink })
}

fn validate_value_type(func: &Func, value: Value, data: &ValueData) -> Result<(), VerifyError> {
    let valid = match data.rep {
        Rep::Tagged => true,
        Rep::TaggedFix | Rep::RawInt => data.ty.is_subset(TypeSet::FIXNUM),
        Rep::RawF64 => data.ty.is_subset(TypeSet::FLOAT),
        // An opaque word is provisionally typed here; the final independent
        // recipe verifier must prove its actual field definition and all uses.
        Rep::RawWord => data.ty == TypeSet::TOP,
        Rep::NumPair => {
            data.ty.is_subset(TypeSet::FIXNUM.join(TypeSet::FLOAT))
                || super::sink_shape::owned_borrowable(func, value, data)
        }
        Rep::Bool => data.ty.is_subset(TypeSet::BOOLEAN),
        Rep::RawPtr { .. } => true,
        Rep::Virtual(_) => data.ty.is_subset(TypeSet::CONS.join(TypeSet::FLOAT)),
    };
    if valid {
        Ok(())
    } else {
        Err(VerifyError::TypeMismatch(value))
    }
}

fn require_tagged(func: &Func, value: Value, inst: Option<Inst>) -> Result<(), VerifyError> {
    let resolved = func
        .resolve(value)
        .ok_or(VerifyError::InvalidValue(value))?;
    if func.values[resolved.index()].rep.is_tagged() {
        Ok(())
    } else {
        Err(VerifyError::RepMismatch { inst, value })
    }
}

fn validate_inst(func: &Func, inst: Inst, data: &InstData) -> Result<(), VerifyError> {
    let operand = |index: usize| -> Result<(Value, &ValueData), VerifyError> {
        let value = *data
            .args
            .get(index)
            .ok_or(VerifyError::OperandArity(inst))?;
        let resolved = func
            .resolve(value)
            .ok_or(VerifyError::InvalidValue(value))?;
        Ok((value, &func.values[resolved.index()]))
    };
    let result = || -> Result<(Value, &ValueData), VerifyError> {
        let value = data.result.ok_or(VerifyError::OperandArity(inst))?;
        Ok((
            value,
            func.values
                .get(value.index())
                .ok_or(VerifyError::InvalidValue(value))?,
        ))
    };
    let rep = |index: usize, expected: Rep| -> Result<(), VerifyError> {
        let (value, actual) = operand(index)?;
        if actual.rep != expected {
            return Err(VerifyError::RepMismatch {
                inst: Some(inst),
                value,
            });
        }
        Ok(())
    };
    let result_rep = |expected: Rep| -> Result<(), VerifyError> {
        let (value, actual) = result()?;
        if actual.rep != expected {
            return Err(VerifyError::RepMismatch {
                inst: Some(inst),
                value,
            });
        }
        Ok(())
    };
    let args = |count| {
        if data.args.len() == count {
            Ok(())
        } else {
            Err(VerifyError::OperandArity(inst))
        }
    };
    let nonempty_fixnum = |ty: TypeSet| !ty.is_bottom() && ty.is_subset(TypeSet::FIXNUM);
    match &data.op {
        Opcode::Sink(op) => super::sink_shape::validate_inst(func, inst, data, op)?,
        Opcode::BoolConst(_) => {
            args(0)?;
            result_rep(Rep::Bool)?;
        }
        Opcode::Const(index) | Opcode::EnvConst(index) => {
            args(0)?;
            if *index as usize >= func.consts.len()
                || matches!(data.op, Opcode::EnvConst(_)) && *index as usize >= func.dynamic_prefix
            {
                return Err(VerifyError::ConstantIndex(inst));
            }
            require_tagged(func, result()?.0, Some(inst))?;
        }
        Opcode::Arg(index) => {
            args(0)?;
            if *index as usize >= func.arity.native_arity() {
                return Err(VerifyError::ArgumentIndex(inst));
            }
            require_tagged(func, result()?.0, Some(inst))?;
        }
        Opcode::OsrSlot(index) => {
            args(0)?;
            if func
                .osr
                .as_ref()
                .is_none_or(|osr| *index as usize >= osr.depth)
            {
                return Err(VerifyError::ArgumentIndex(inst));
            }
            require_tagged(func, result()?.0, Some(inst))?;
        }
        Opcode::TagFix => {
            args(1)?;
            rep(0, Rep::RawInt)?;
            require_tagged(func, result()?.0, Some(inst))?;
            let (output, output_data) = result()?;
            if !nonempty_fixnum(output_data.ty) {
                return Err(VerifyError::TypeMismatch(output));
            }
        }
        Opcode::UntagFix => {
            args(1)?;
            let (input, input_data) = operand(0)?;
            require_tagged(func, input, Some(inst))?;
            if !nonempty_fixnum(input_data.ty) {
                return Err(VerifyError::TypeMismatch(input));
            }
            result_rep(Rep::RawInt)?;
        }
        Opcode::UnboxF64 => {
            args(1)?;
            require_tagged(func, operand(0)?.0, Some(inst))?;
            result_rep(Rep::RawF64)?;
        }
        Opcode::BoolToLisp => {
            args(1)?;
            rep(0, Rep::Bool)?;
            require_tagged(func, result()?.0, Some(inst))?;
        }
        Opcode::IsNonNil | Opcode::TypeTest(_) => {
            args(1)?;
            require_tagged(func, operand(0)?.0, Some(inst))?;
            result_rep(Rep::Bool)?;
        }
        Opcode::Eq => {
            args(2)?;
            for &value in &data.args {
                require_tagged(func, value, Some(inst))?;
            }
            result_rep(Rep::Bool)?;
        }
        Opcode::FixAdd { .. }
        | Opcode::FixSub { .. }
        | Opcode::FixMul { .. }
        | Opcode::FixDiv
        | Opcode::FixRem
        | Opcode::FixMinMax(_) => {
            args(2)?;
            let expected = result()?.1.rep;
            if !matches!(expected, Rep::TaggedFix | Rep::RawInt) {
                return Err(VerifyError::RepMismatch {
                    inst: Some(inst),
                    value: result()?.0,
                });
            }
            rep(0, expected)?;
            rep(1, expected)?;
        }
        Opcode::FixCmp(_) => {
            args(2)?;
            let expected = operand(0)?.1.rep;
            if !matches!(expected, Rep::TaggedFix | Rep::RawInt) {
                return Err(VerifyError::RepMismatch {
                    inst: Some(inst),
                    value: operand(0)?.0,
                });
            }
            rep(1, expected)?;
            result_rep(Rep::Bool)?;
        }
        Opcode::F64Add | Opcode::F64Sub | Opcode::F64Mul | Opcode::F64Div => {
            args(2)?;
            rep(0, Rep::RawF64)?;
            rep(1, Rep::RawF64)?;
            result_rep(Rep::RawF64)?;
        }
        Opcode::F64Cmp(_) => {
            args(2)?;
            rep(0, Rep::RawF64)?;
            rep(1, Rep::RawF64)?;
            result_rep(Rep::Bool)?;
        }
        Opcode::F64Neg | Opcode::F64Sqrt => {
            args(1)?;
            rep(0, Rep::RawF64)?;
            result_rep(Rep::RawF64)?;
        }
        Opcode::F64FromFix => {
            args(1)?;
            if !matches!(operand(0)?.1.rep, Rep::TaggedFix | Rep::RawInt) {
                return Err(VerifyError::RepMismatch {
                    inst: Some(inst),
                    value: operand(0)?.0,
                });
            }
            result_rep(Rep::RawF64)?;
        }
        Opcode::CheckType(ty) | Opcode::Refine(ty) => {
            args(1)?;
            let (input, actual) = operand(0)?;
            let (output, output_data) = result()?;
            // TaggedFix and Tagged have identical physical words. A real
            // guard may establish the narrower representation; a pure view
            // needs a verifier-visible declared proof on its operand. The
            // reverse view preserves the existing result representation,
            // including an impossible Tagged/BOTTOM guard kept until fold.
            let tagged_fix_view = actual.rep == Rep::Tagged
                && output_data.rep == Rep::TaggedFix
                && nonempty_fixnum(*ty)
                && nonempty_fixnum(output_data.ty)
                && (matches!(data.op, Opcode::CheckType(_)) || nonempty_fixnum(actual.ty));
            let tagged_view = actual.rep == Rep::TaggedFix
                && output_data.rep == Rep::Tagged
                && nonempty_fixnum(actual.ty);
            if actual.rep != output_data.rep && !tagged_fix_view && !tagged_view {
                return Err(VerifyError::RepMismatch {
                    inst: Some(inst),
                    value: input,
                });
            }
            if !output_data.ty.is_subset(actual.ty.meet(*ty)) {
                return Err(VerifyError::TypeMismatch(output));
            }
        }
        Opcode::CheckNonZero | Opcode::CheckEq(_) => {
            args(1)?;
        }
        Opcode::CheckBounds => {
            args(2)?;
            // Index and length have independent scalar representations. A
            // successful result preserves the index word and declaration;
            // a result-free guard keeps the same operand contract.
            for n in 0..2 {
                let (value, actual) = operand(n)?;
                if !matches!(actual.rep, Rep::Tagged | Rep::TaggedFix | Rep::RawInt)
                    || !nonempty_fixnum(actual.ty)
                {
                    return Err(VerifyError::TypeMismatch(value));
                }
            }
            if data.result.is_some() {
                let (value, output) = result()?;
                let input = operand(0)?.1;
                if output.rep != input.rep {
                    return Err(VerifyError::RepMismatch {
                        inst: Some(inst),
                        value,
                    });
                }
                if !nonempty_fixnum(output.ty) || !output.ty.is_subset(input.ty) {
                    return Err(VerifyError::TypeMismatch(value));
                }
            }
        }
        Opcode::CheckNoOverflow => {
            args(1)?;
            rep(0, Rep::Bool)?;
        }
        Opcode::Select => {
            args(3)?;
            rep(0, Rep::Bool)?;
            let expected = result()?.1.rep;
            rep(1, expected)?;
            rep(2, expected)?;
        }
        Opcode::LoadVecSlots => {
            args(1)?;
            require_tagged(func, operand(0)?.0, Some(inst))?;
            let (value, data) = result()?;
            if data.rep
                != (Rep::RawPtr {
                    base: operand(0)?.0,
                })
            {
                return Err(VerifyError::RepMismatch {
                    inst: Some(inst),
                    value,
                });
            }
        }
        Opcode::LoadF64 => {
            args(1)?;
            require_tagged(func, operand(0)?.0, Some(inst))?;
            result_rep(Rep::RawF64)?;
        }
        Opcode::AllocFloat => {
            args(1)?;
            rep(0, Rep::RawF64)?;
            require_tagged(func, result()?.0, Some(inst))?;
        }
        Opcode::PublishRoot => {
            args(1)?;
            let (value, actual) = operand(0)?;
            if actual.rep != Rep::Tagged {
                return Err(VerifyError::PublishedNonTagged(value));
            }
        }
        Opcode::Call { .. } | Opcode::Builtin(_) | Opcode::Opaque(_) => {
            for &value in &data.args {
                require_tagged(func, value, Some(inst))?;
            }
            if let Some(value) = data.result {
                require_tagged(func, value, Some(inst))?;
            }
        }
        Opcode::OpaqueBool(op) => {
            args(opaque_bool_arity(op).ok_or(VerifyError::OperandArity(inst))?)?;
            for &value in &data.args {
                require_tagged(func, value, Some(inst))?;
            }
            result_rep(Rep::Bool)?;
        }
        Opcode::LoadVecLen if result()?.1.rep == Rep::RawInt => {
            args(1)?;
            let (base, input) = operand(0)?;
            if input.rep != Rep::Tagged
                || input.ty.is_bottom()
                || !input.ty.is_subset(TypeSet::VECTOR.join(TypeSet::RECORD))
            {
                return Err(VerifyError::TypeMismatch(base));
            }
            let (value, output) = result()?;
            let length = TypeSet::fixnum_range(super::types::Range {
                lo: 0,
                hi: super::types::Range::FULL.hi,
            });
            if output.ty != length
                || data.eff != Effects::READ_HEAP
                || data.mem != super::mem::AliasClass::Unknown
            {
                return Err(VerifyError::TypeMismatch(value));
            }
            // Ordinary typing certifies scalar layout, never pointer authority.
            // The final original-Aref sidecar verifies actual ordered guards.
        }
        Opcode::LoadCar | Opcode::LoadCdr | Opcode::LoadVecLen | Opcode::LoadRecTag => {
            args(1)?;
            require_tagged(func, operand(0)?.0, Some(inst))?;
            require_tagged(func, result()?.0, Some(inst))?;
        }
        Opcode::StoreCar | Opcode::StoreCdr | Opcode::AllocCons => {
            args(2)?;
            for &value in &data.args {
                require_tagged(func, value, Some(inst))?;
            }
            if let Some(value) = data.result {
                require_tagged(func, value, Some(inst))?;
            }
        }
        Opcode::LoadVecElem | Opcode::StoreVecElem => {
            args(if matches!(data.op, Opcode::LoadVecElem) {
                2
            } else {
                3
            })?;
            // Element addressing may consume a derived pointer and raw index.
            if let Some(value) = data.result {
                require_tagged(func, value, Some(inst))?;
            }
        }
        Opcode::LoadSymValue(_) => {
            args(0)?;
            require_tagged(func, result()?.0, Some(inst))?;
        }
        Opcode::StoreSymValue(_) => {
            args(1)?;
            require_tagged(func, operand(0)?.0, Some(inst))?;
        }
        Opcode::InlineEntry(_) => {
            for &value in &data.args {
                require_tagged(func, value, Some(inst))?;
            }
        }
        Opcode::ItuGuard(_) => {
            args(0)?;
        }
        Opcode::Poll => {
            args(0)?;
        }
    }
    Ok(())
}

fn check_dominance(
    func: &Func,
    positions: &[Option<(Block, usize)>],
    dom: &Dominance,
    value: Value,
    block: Block,
    position: usize,
    inst: Option<Inst>,
) -> Result<(), VerifyError> {
    let resolved = func
        .resolve(value)
        .ok_or(VerifyError::InvalidValue(value))?;
    let data = &func.values[resolved.index()];
    let (def_block, def_position) = match data.def {
        ValueDef::Param { block, .. } => (block, None),
        ValueDef::Inst(def) => {
            let (block, position) = positions[def.index()].ok_or(VerifyError::DetachedInst(def))?;
            (block, Some(position))
        }
        ValueDef::Alias(_) => return Err(VerifyError::AliasCycle(value)),
    };
    let dominates = if def_block == block {
        def_position.is_none_or(|def| def < position)
    } else {
        dom.dominates(def_block, block)
    };
    if !dominates {
        return Err(VerifyError::NonDominating { value, block, inst });
    }
    if let Rep::RawPtr { base } = data.rep {
        // The keep-alive dependency belongs to every pointer use, including
        // framestates, so it cannot be accidentally dropped by a later pass.
        let resolved_base = func.resolve(base).ok_or(VerifyError::InvalidValue(base))?;
        if resolved_base == resolved
            || matches!(
                func.values.get(resolved_base.index()).map(|v| v.rep),
                Some(Rep::RawPtr { .. })
            )
        {
            return Err(VerifyError::RepMismatch { inst, value });
        }
        check_dominance(func, positions, dom, base, block, position, inst)?;
        if !func.values[func
            .resolve(base)
            .ok_or(VerifyError::InvalidValue(base))?
            .index()]
        .ty
        .may_need_root()
        {
            return Err(VerifyError::TypeMismatch(base));
        }
    }
    Ok(())
}

/// Cooper-style immediate dominators followed by dominator-tree DFS intervals.
/// Uses O(blocks) storage and answers repeated frame-use queries in O(1).
/// Threading: immutable intervals derived from invocation-local compiler data.
struct Dominance {
    enter: Vec<usize>,
    exit: Vec<usize>,
}

impl Dominance {
    #[doc(hidden)]
    pub fn new(func: &Func, preds: &[Vec<Block>]) -> Self {
        let mut visited = vec![false; func.blocks.len()];
        let mut post = Vec::new();
        let mut walk = vec![(func.entry, false)];
        while let Some((block, exiting)) = walk.pop() {
            if exiting {
                post.push(block);
                continue;
            }
            if std::mem::replace(&mut visited[block.index()], true) {
                continue;
            }
            walk.push((block, true));
            for edge in func.blocks[block.index()].term.edges().into_iter().rev() {
                if !visited[edge.target.index()] {
                    walk.push((edge.target, false));
                }
            }
        }
        post.reverse();
        let mut order = vec![usize::MAX; func.blocks.len()];
        for (index, &block) in post.iter().enumerate() {
            order[block.index()] = index;
        }
        let mut idom = vec![None; func.blocks.len()];
        idom[func.entry.index()] = Some(func.entry);
        let mut changed = true;
        while changed {
            changed = false;
            for &block in post.iter().skip(1) {
                let mut incoming = preds[block.index()]
                    .iter()
                    .copied()
                    .filter(|p| idom[p.index()].is_some());
                let Some(mut parent) = incoming.next() else {
                    continue;
                };
                for mut other in incoming {
                    while parent != other {
                        while order[parent.index()] > order[other.index()] {
                            parent = idom[parent.index()].expect("known predecessor");
                        }
                        while order[other.index()] > order[parent.index()] {
                            other = idom[other.index()].expect("known predecessor");
                        }
                    }
                }
                if idom[block.index()] != Some(parent) {
                    idom[block.index()] = Some(parent);
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); func.blocks.len()];
        for (index, parent) in idom.iter().enumerate() {
            let block = Block(index as u32);
            if let Some(parent) = *parent
                && parent != block
            {
                children[parent.index()].push(block);
            }
        }
        let mut enter = vec![usize::MAX; func.blocks.len()];
        let mut exit = vec![usize::MAX; func.blocks.len()];
        let mut walk = vec![(func.entry, false)];
        let mut clock = 0;
        while let Some((block, exiting)) = walk.pop() {
            if exiting {
                exit[block.index()] = clock;
            } else {
                enter[block.index()] = clock;
                walk.push((block, true));
                walk.extend(children[block.index()].iter().rev().map(|&b| (b, false)));
            }
            clock += 1;
        }
        Self { enter, exit }
    }

    #[doc(hidden)]
    pub fn dominates(&self, definition: Block, block: Block) -> bool {
        definition == block
            || self.enter[definition.index()] != usize::MAX
                && self.enter[definition.index()] <= self.enter[block.index()]
                && self.exit[block.index()] <= self.exit[definition.index()]
    }
}
