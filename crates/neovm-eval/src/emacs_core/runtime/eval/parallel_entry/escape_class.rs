//! Cold semantic classification for parallel-owner escape attribution.
//!
//! Every helper here runs ONLY on an escape path (after a ticket is taken or on
//! entry refusal) and never on an owner-local hot loop.

use super::driver_core::{EscapeAttribution, TicketEscapeClass};
use crate::emacs_core::bytecode::chunk::ByteCodeFunction;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::parallel_exec::dispatch::{
    AdmissionContext, admits_owner_slot, opcode_slot, primitive_slot_by_name,
};
use crate::emacs_core::eval::parallel_exec::vm::{CallEscape, ready_bytecode_ops};
use crate::emacs_core::subr::effect_schema::{ParallelArm, SealedAuthority, WorldSplit};
use neovm_value::intern::resolve_sym;
use neovm_value::tagged::bytecode::opcode::Op;
use neovm_value::value::Value;

const MAX_ALIAS_HOPS: usize = 16;

/// Priority rank for choosing the dominant unadmitted domain when an entire
/// byte-code callee is serialized because it contains multiple non-admitted
/// opcodes (e.g. `with-temp-buffer` emits both buffer ops and
/// `UnwindProtectPop`; a `setcar` kernel creates one cons cell and mutates it
/// in a loop). Higher rank wins.
#[cold]
const fn unadmitted_class_rank(class: TicketEscapeClass) -> u8 {
    match class {
        TicketEscapeClass::HostRoute => 7,
        TicketEscapeClass::Buffer => 6,
        TicketEscapeClass::Hash => 5,
        TicketEscapeClass::SetcarWrite => 4,
        TicketEscapeClass::Vector => 3,
        TicketEscapeClass::Specials => 2,
        TicketEscapeClass::ConsAlloc => 1,
        TicketEscapeClass::OtherWorld => 0,
    }
}

/// Classify one bytecode opcode that escaped to a serial ticket.
///
/// Exhaustive over [`Op`] so newly added opcodes must choose their class
/// explicitly rather than falling through silently.
#[cold]
pub(crate) fn classify_opcode_escape(op: &Op, constants: &[Value]) -> TicketEscapeClass {
    match op {
        Op::VarRef(_)
        | Op::VarSet(_)
        | Op::VarBind(_)
        | Op::Unbind(_)
        | Op::SymbolValue
        | Op::Set => TicketEscapeClass::Specials,

        Op::SaveCurrentBuffer
        | Op::SaveExcursion
        | Op::SaveRestriction
        | Op::SaveWindowExcursion => TicketEscapeClass::Buffer,

        Op::Cons | Op::List(_) => TicketEscapeClass::ConsAlloc,

        Op::Aref | Op::Aset => TicketEscapeClass::Vector,

        Op::Setcar | Op::Setcdr => TicketEscapeClass::SetcarWrite,

        Op::CallBuiltinSym(sym, _) => classify_subr_name(resolve_sym(*sym)),
        Op::CallBuiltin(const_idx, _) => constants
            .get(*const_idx as usize)
            .and_then(|v| v.as_symbol_id(neovm_value::tagged::SymbolMode::Positioned))
            .map_or(TicketEscapeClass::OtherWorld, |sym| {
                classify_subr_name(resolve_sym(sym))
            }),

        Op::Constant(_)
        | Op::Nil
        | Op::True
        | Op::Pop
        | Op::Dup
        | Op::StackRef(_)
        | Op::StackSet(_)
        | Op::DiscardN(_)
        | Op::Call(_)
        | Op::Apply(_)
        | Op::Goto(_)
        | Op::GotoIfNil(_)
        | Op::GotoIfNotNil(_)
        | Op::GotoIfNilElsePop(_)
        | Op::GotoIfNotNilElsePop(_)
        | Op::Switch
        | Op::Return
        | Op::Add
        | Op::Sub
        | Op::Mul
        | Op::Div
        | Op::Rem
        | Op::Add1
        | Op::Sub1
        | Op::Negate
        | Op::Eqlsign
        | Op::Gtr
        | Op::Lss
        | Op::Leq
        | Op::Geq
        | Op::Max
        | Op::Min
        | Op::Car
        | Op::Cdr
        | Op::Length
        | Op::Nth
        | Op::Nthcdr
        | Op::CarSafe
        | Op::CdrSafe
        | Op::Elt
        | Op::Nconc
        | Op::Nreverse
        | Op::Member
        | Op::Memq
        | Op::Assq
        | Op::Symbolp
        | Op::Consp
        | Op::Stringp
        | Op::Listp
        | Op::Integerp
        | Op::Numberp
        | Op::Null
        | Op::Not
        | Op::Eq
        | Op::Equal
        | Op::Concat(_)
        | Op::Substring
        | Op::StringEqual
        | Op::StringLessp
        | Op::SymbolFunction
        | Op::Fset
        | Op::Get
        | Op::Put
        | Op::PushConditionCase(_)
        | Op::PushConditionCaseRaw(_)
        | Op::PushCatch(_)
        | Op::PopHandler
        | Op::UnwindProtectPop
        | Op::Throw
        | Op::MakeClosure(_)
        | Op::TrapOutOfRangeConstant(_) => TicketEscapeClass::OtherWorld,
    }
}

/// Classify a primitive subr by Lisp name.
#[cold]
pub(crate) fn classify_subr_name(name: &str) -> TicketEscapeClass {
    if let Some(slot) = primitive_slot_by_name(name) {
        match slot.arm {
            ParallelArm::Sealed(SealedAuthority::HashRead) => return TicketEscapeClass::Hash,
            ParallelArm::Sealed(SealedAuthority::ConsAllocation) => {
                return TicketEscapeClass::ConsAlloc;
            }
            ParallelArm::Sealed(SealedAuthority::ConsFieldWrite) => {
                return TicketEscapeClass::SetcarWrite;
            }
            ParallelArm::World(WorldSplit::PlainVar(_)) => return TicketEscapeClass::Specials,
            _ => {}
        }
    }

    match name {
        // Hash-table primitives.
        "make-hash-table"
        | "gethash"
        | "puthash"
        | "remhash"
        | "clrhash"
        | "maphash"
        | "copy-hash-table"
        | "hash-table-count"
        | "hash-table-size"
        | "hash-table-test"
        | "hash-table-weakness"
        | "hash-table-rehash-size"
        | "hash-table-rehash-threshold"
        | "hash-table-p"
        | "sxhash"
        | "sxhash-eq"
        | "sxhash-eql"
        | "sxhash-equal"
        | "sxhash-equal-including-properties" => TicketEscapeClass::Hash,

        // Dynamic/special and buffer-local variable primitives.
        "symbol-value"
        | "set"
        | "default-value"
        | "set-default"
        | "default-boundp"
        | "boundp"
        | "makunbound"
        | "make-local-variable"
        | "make-variable-buffer-local"
        | "kill-local-variable"
        | "kill-all-local-variables"
        | "local-variable-p"
        | "local-variable-if-set-p"
        | "buffer-local-value"
        | "buffer-local-boundp"
        | "buffer-local-variables"
        | "special-variable-p" => TicketEscapeClass::Specials,

        // Cons/list allocation primitives.
        "cons" | "list" | "make-list" | "append" | "copy-alist" | "copy-tree"
        | "number-sequence" => TicketEscapeClass::ConsAlloc,

        // Cons-cell mutation primitives.
        "setcar" | "setcdr" => TicketEscapeClass::SetcarWrite,

        // Vector/array/record primitives.
        "make-vector"
        | "vector"
        | "aref"
        | "aset"
        | "vconcat"
        | "fillarray"
        | "bool-vector"
        | "make-bool-vector"
        | "make-record"
        | "record"
        | "make-char-table"
        | "char-table-range"
        | "set-char-table-range" => TicketEscapeClass::Vector,

        // Buffer, point, marker, text-property, overlay, and buffer-search primitives.
        "point"
        | "point-min"
        | "point-max"
        | "goto-char"
        | "current-buffer"
        | "set-buffer"
        | "buffer-size"
        | "buffer-name"
        | "buffer-string"
        | "buffer-substring"
        | "buffer-substring-no-properties"
        | "buffer-chars-modified-tick"
        | "buffer-modified-tick"
        | "buffer-modified-p"
        | "set-buffer-modified-p"
        | "buffer-live-p"
        | "buffer-list"
        | "get-buffer"
        | "get-buffer-create"
        | "generate-new-buffer"
        | "generate-new-buffer-name"
        | "kill-buffer"
        | "rename-buffer"
        | "erase-buffer"
        | "insert"
        | "insert-before-markers"
        | "insert-char"
        | "insert-buffer-substring"
        | "delete-region"
        | "delete-char"
        | "delete-and-extract-region"
        | "char-after"
        | "char-before"
        | "following-char"
        | "preceding-char"
        | "bobp"
        | "eobp"
        | "bolp"
        | "eolp"
        | "forward-char"
        | "backward-char"
        | "forward-line"
        | "forward-word"
        | "line-beginning-position"
        | "line-end-position"
        | "narrow-to-region"
        | "widen"
        | "save-excursion"
        | "save-restriction"
        | "save-current-buffer"
        | "mark-marker"
        | "point-marker"
        | "make-marker"
        | "set-marker"
        | "marker-position"
        | "marker-buffer"
        | "search-forward"
        | "search-backward"
        | "re-search-forward"
        | "re-search-backward"
        | "looking-at"
        | "skip-chars-forward"
        | "skip-chars-backward"
        | "get-text-property"
        | "put-text-property"
        | "add-text-properties"
        | "remove-text-properties"
        | "set-text-properties"
        | "text-properties-at"
        | "next-property-change"
        | "previous-property-change"
        | "char-syntax"
        | "syntax-table"
        | "set-syntax-table"
        | "make-overlay"
        | "delete-overlay"
        | "overlay-put"
        | "overlay-get"
        | "overlays-at"
        | "overlays-in"
        | "subst-char-in-region"
        | "replace-match"
        | "match-beginning"
        | "match-end"
        | "match-string"
        | "match-data"
        | "set-match-data"
        | "indent-to"
        | "current-column"
        | "move-to-column" => TicketEscapeClass::Buffer,

        _ => TicketEscapeClass::OtherWorld,
    }
}

#[cfg(test)]
static BYTECODE_ESCAPE_CLASS_SCANS_FOR_TEST: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn bytecode_escape_class_scans_for_test() -> u64 {
    BYTECODE_ESCAPE_CLASS_SCANS_FOR_TEST.load(std::sync::atomic::Ordering::Relaxed)
}

/// Scan decoded instructions of an unadmitted byte-code function and return
/// the dominant domain class among its non-admitted opcodes.
#[cold]
pub(crate) fn classify_bytecode_ops_unadmitted(
    ops: &[Op],
    constants: &[Value],
) -> TicketEscapeClass {
    #[cfg(test)]
    BYTECODE_ESCAPE_CLASS_SCANS_FOR_TEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut best = TicketEscapeClass::OtherWorld;
    let mut best_rank = 0u8;
    for op in ops {
        if matches!(op, Op::Call(_)) || admits_owner_slot(opcode_slot(op), AdmissionContext::Opcode)
        {
            continue;
        }
        let class = classify_opcode_escape(op, constants);
        let rank = unadmitted_class_rank(class);
        if rank > best_rank {
            best = class;
            best_rank = rank;
        }
    }
    best
}

/// Inspect a byte-code function that was not admitted to owner-local execution
/// and return the dominant domain class among its non-admitted opcodes.
///
/// Cached per `ByteCodeFunction` in `LazyGnuCode::owner_escape_class` keyed by
/// `owner_admission_policy()`, so repeated calls to the same unadmitted callee
/// are O(1) (one Acquire load, zero body scan while holding the ticket).
#[cold]
fn classify_bytecode_unadmitted(bc: &ByteCodeFunction) -> TicketEscapeClass {
    let policy_gen = crate::emacs_core::eval::parallel_exec::owner_ports::owner_admission_policy();
    if let Some(lazy) = bc.lazy_gnu_code().as_ref()
        && let Some(tag) = lazy.peek_owner_escape_class(policy_gen)
        && let Some(class) = TicketEscapeClass::from_u8(tag)
    {
        return class;
    }
    let ops = ready_bytecode_ops(bc).unwrap_or_else(|| bc.ops());
    let class = classify_bytecode_ops_unadmitted(ops, bc.constants().as_slice());
    if let Some(lazy) = bc.lazy_gnu_code().as_ref() {
        lazy.store_owner_escape_class(policy_gen, class as u8);
    }
    class
}

/// Classify a call-site escape while attached to `ctx` under a ticket.
#[cold]
pub(crate) fn classify_callee_escape(
    ctx: &Context,
    func_val: Value,
    call_escape: Option<CallEscape>,
) -> EscapeAttribution {
    let mut resolved = func_val;
    for _ in 0..MAX_ALIAS_HOPS {
        let Some(sym) = resolved.as_symbol_id(neovm_value::tagged::SymbolMode::Positioned) else {
            break;
        };
        let Some(next) = ctx.obarray.symbol_function_id(sym) else {
            break;
        };
        resolved = next;
    }

    if let Some(subr_sym) = resolved.as_subr_id() {
        return EscapeAttribution::per_op(classify_subr_name(resolve_sym(subr_sym)));
    }

    let is_structural_call_escape = matches!(
        call_escape,
        Some(
            CallEscape::Depth
                | CallEscape::WrongNargs
                | CallEscape::StackBudget
                | CallEscape::DebugOnNextCall
                | CallEscape::ColdAdmission
                | CallEscape::CompilerOverrides
                | CallEscape::FunctionEpoch
                | CallEscape::PrimitiveSignaled
        )
    );
    if is_structural_call_escape {
        return EscapeAttribution::per_op(TicketEscapeClass::OtherWorld);
    }

    if let Some(bc) = resolved.bytecode_data_if_materialized() {
        return EscapeAttribution::unadmitted_callee(classify_bytecode_unadmitted(bc));
    }

    EscapeAttribution::unadmitted_callee(TicketEscapeClass::OtherWorld)
}

/// Classify a parallel thread entry function that [`super::owner_local::admitted_entry`]
/// refused to enter owner-locally (entire thread body runs serially).
#[cold]
pub(crate) fn classify_entry_refusal(ctx: &Context, function: Value) -> EscapeAttribution {
    classify_callee_escape(ctx, function, None)
}
