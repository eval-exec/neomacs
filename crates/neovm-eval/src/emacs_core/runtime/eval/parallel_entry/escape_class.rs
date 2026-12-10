//! Cold semantic classification for parallel-owner escape attribution.
//!
//! Every helper here runs ONLY on an escape path (after a ticket is taken or on
//! entry refusal) and never on an owner-local hot loop.

use super::driver_core::{EscapeAttribution, TicketEscapeClass};
use crate::emacs_core::bytecode::chunk::ByteCodeFunction;
use crate::emacs_core::bytecode::owner_mode::CallEscape;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::parallel_exec::dispatch::{
    AdmissionContext, admits_owner_slot, opcode_slot, primitive_slot, ready_bytecode_ops,
};
use crate::emacs_core::subr::effect_catalog::inventory;
use crate::emacs_core::subr::effect_schema::{
    CatalogKind, ParallelArm, SealedAuthority, WorldSplit,
};
use neovm_value::intern::{SymId, intern};
use neovm_value::tagged::bytecode::opcode::Op;
use neovm_value::value::Value;
use rustc_hash::FxHashMap;
use std::sync::OnceLock;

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

        Op::CallBuiltinSym(sym, _) => classify_subr_sym(*sym),
        Op::CallBuiltin(const_idx, _) => constants
            .get(*const_idx as usize)
            .and_then(|v| v.as_symbol_id(neovm_value::tagged::SymbolMode::Positioned))
            .map_or(TicketEscapeClass::OtherWorld, classify_subr_sym),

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

/// Explicit non-`OtherWorld` primitive classifications supplementing the
/// sealed/world entries in `effect_inventory.inc`.
const EXPLICIT_SUBR_CLASSES: &[(&str, TicketEscapeClass)] = &[
    // Hash-table primitives.
    ("make-hash-table", TicketEscapeClass::Hash),
    ("gethash", TicketEscapeClass::Hash),
    ("puthash", TicketEscapeClass::Hash),
    ("remhash", TicketEscapeClass::Hash),
    ("clrhash", TicketEscapeClass::Hash),
    ("maphash", TicketEscapeClass::Hash),
    ("copy-hash-table", TicketEscapeClass::Hash),
    ("hash-table-count", TicketEscapeClass::Hash),
    ("hash-table-size", TicketEscapeClass::Hash),
    ("hash-table-test", TicketEscapeClass::Hash),
    ("hash-table-weakness", TicketEscapeClass::Hash),
    ("hash-table-rehash-size", TicketEscapeClass::Hash),
    ("hash-table-rehash-threshold", TicketEscapeClass::Hash),
    ("hash-table-p", TicketEscapeClass::Hash),
    ("sxhash", TicketEscapeClass::Hash),
    ("sxhash-eq", TicketEscapeClass::Hash),
    ("sxhash-eql", TicketEscapeClass::Hash),
    ("sxhash-equal", TicketEscapeClass::Hash),
    ("sxhash-equal-including-properties", TicketEscapeClass::Hash),
    // Dynamic/special and buffer-local variable primitives.
    ("symbol-value", TicketEscapeClass::Specials),
    ("set", TicketEscapeClass::Specials),
    ("default-value", TicketEscapeClass::Specials),
    ("set-default", TicketEscapeClass::Specials),
    ("default-boundp", TicketEscapeClass::Specials),
    ("boundp", TicketEscapeClass::Specials),
    ("makunbound", TicketEscapeClass::Specials),
    ("make-local-variable", TicketEscapeClass::Specials),
    ("make-variable-buffer-local", TicketEscapeClass::Specials),
    ("kill-local-variable", TicketEscapeClass::Specials),
    ("kill-all-local-variables", TicketEscapeClass::Specials),
    ("local-variable-p", TicketEscapeClass::Specials),
    ("local-variable-if-set-p", TicketEscapeClass::Specials),
    ("buffer-local-value", TicketEscapeClass::Specials),
    ("buffer-local-boundp", TicketEscapeClass::Specials),
    ("buffer-local-variables", TicketEscapeClass::Specials),
    ("special-variable-p", TicketEscapeClass::Specials),
    // Cons/list allocation primitives.
    ("cons", TicketEscapeClass::ConsAlloc),
    ("list", TicketEscapeClass::ConsAlloc),
    ("make-list", TicketEscapeClass::ConsAlloc),
    ("append", TicketEscapeClass::ConsAlloc),
    ("copy-alist", TicketEscapeClass::ConsAlloc),
    ("copy-tree", TicketEscapeClass::ConsAlloc),
    ("number-sequence", TicketEscapeClass::ConsAlloc),
    // Cons-cell mutation primitives.
    ("setcar", TicketEscapeClass::SetcarWrite),
    ("setcdr", TicketEscapeClass::SetcarWrite),
    // Vector/array/record primitives.
    ("make-vector", TicketEscapeClass::Vector),
    ("vector", TicketEscapeClass::Vector),
    ("aref", TicketEscapeClass::Vector),
    ("aset", TicketEscapeClass::Vector),
    ("vconcat", TicketEscapeClass::Vector),
    ("fillarray", TicketEscapeClass::Vector),
    ("bool-vector", TicketEscapeClass::Vector),
    ("make-bool-vector", TicketEscapeClass::Vector),
    ("make-record", TicketEscapeClass::Vector),
    ("record", TicketEscapeClass::Vector),
    ("make-char-table", TicketEscapeClass::Vector),
    ("char-table-range", TicketEscapeClass::Vector),
    ("set-char-table-range", TicketEscapeClass::Vector),
    // Buffer, point, marker, text-property, overlay, and buffer-search primitives.
    ("point", TicketEscapeClass::Buffer),
    ("point-min", TicketEscapeClass::Buffer),
    ("point-max", TicketEscapeClass::Buffer),
    ("goto-char", TicketEscapeClass::Buffer),
    ("current-buffer", TicketEscapeClass::Buffer),
    ("set-buffer", TicketEscapeClass::Buffer),
    ("buffer-size", TicketEscapeClass::Buffer),
    ("buffer-name", TicketEscapeClass::Buffer),
    ("buffer-string", TicketEscapeClass::Buffer),
    ("buffer-substring", TicketEscapeClass::Buffer),
    ("buffer-substring-no-properties", TicketEscapeClass::Buffer),
    ("buffer-chars-modified-tick", TicketEscapeClass::Buffer),
    ("buffer-modified-tick", TicketEscapeClass::Buffer),
    ("buffer-modified-p", TicketEscapeClass::Buffer),
    ("set-buffer-modified-p", TicketEscapeClass::Buffer),
    ("buffer-live-p", TicketEscapeClass::Buffer),
    ("buffer-list", TicketEscapeClass::Buffer),
    ("get-buffer", TicketEscapeClass::Buffer),
    ("get-buffer-create", TicketEscapeClass::Buffer),
    ("generate-new-buffer", TicketEscapeClass::Buffer),
    ("generate-new-buffer-name", TicketEscapeClass::Buffer),
    ("kill-buffer", TicketEscapeClass::Buffer),
    ("rename-buffer", TicketEscapeClass::Buffer),
    ("erase-buffer", TicketEscapeClass::Buffer),
    ("insert", TicketEscapeClass::Buffer),
    ("insert-before-markers", TicketEscapeClass::Buffer),
    ("insert-char", TicketEscapeClass::Buffer),
    ("insert-buffer-substring", TicketEscapeClass::Buffer),
    ("delete-region", TicketEscapeClass::Buffer),
    ("delete-char", TicketEscapeClass::Buffer),
    ("delete-and-extract-region", TicketEscapeClass::Buffer),
    ("char-after", TicketEscapeClass::Buffer),
    ("char-before", TicketEscapeClass::Buffer),
    ("following-char", TicketEscapeClass::Buffer),
    ("preceding-char", TicketEscapeClass::Buffer),
    ("bobp", TicketEscapeClass::Buffer),
    ("eobp", TicketEscapeClass::Buffer),
    ("bolp", TicketEscapeClass::Buffer),
    ("eolp", TicketEscapeClass::Buffer),
    ("forward-char", TicketEscapeClass::Buffer),
    ("backward-char", TicketEscapeClass::Buffer),
    ("forward-line", TicketEscapeClass::Buffer),
    ("forward-word", TicketEscapeClass::Buffer),
    ("line-beginning-position", TicketEscapeClass::Buffer),
    ("line-end-position", TicketEscapeClass::Buffer),
    ("narrow-to-region", TicketEscapeClass::Buffer),
    ("widen", TicketEscapeClass::Buffer),
    ("save-excursion", TicketEscapeClass::Buffer),
    ("save-restriction", TicketEscapeClass::Buffer),
    ("save-current-buffer", TicketEscapeClass::Buffer),
    ("mark-marker", TicketEscapeClass::Buffer),
    ("point-marker", TicketEscapeClass::Buffer),
    ("make-marker", TicketEscapeClass::Buffer),
    ("set-marker", TicketEscapeClass::Buffer),
    ("marker-position", TicketEscapeClass::Buffer),
    ("marker-buffer", TicketEscapeClass::Buffer),
    ("search-forward", TicketEscapeClass::Buffer),
    ("search-backward", TicketEscapeClass::Buffer),
    ("re-search-forward", TicketEscapeClass::Buffer),
    ("re-search-backward", TicketEscapeClass::Buffer),
    ("looking-at", TicketEscapeClass::Buffer),
    ("skip-chars-forward", TicketEscapeClass::Buffer),
    ("skip-chars-backward", TicketEscapeClass::Buffer),
    ("get-text-property", TicketEscapeClass::Buffer),
    ("put-text-property", TicketEscapeClass::Buffer),
    ("add-text-properties", TicketEscapeClass::Buffer),
    ("remove-text-properties", TicketEscapeClass::Buffer),
    ("set-text-properties", TicketEscapeClass::Buffer),
    ("text-properties-at", TicketEscapeClass::Buffer),
    ("next-property-change", TicketEscapeClass::Buffer),
    ("previous-property-change", TicketEscapeClass::Buffer),
    ("char-syntax", TicketEscapeClass::Buffer),
    ("syntax-table", TicketEscapeClass::Buffer),
    ("set-syntax-table", TicketEscapeClass::Buffer),
    ("make-overlay", TicketEscapeClass::Buffer),
    ("delete-overlay", TicketEscapeClass::Buffer),
    ("overlay-put", TicketEscapeClass::Buffer),
    ("overlay-get", TicketEscapeClass::Buffer),
    ("overlays-at", TicketEscapeClass::Buffer),
    ("overlays-in", TicketEscapeClass::Buffer),
    ("subst-char-in-region", TicketEscapeClass::Buffer),
    ("replace-match", TicketEscapeClass::Buffer),
    ("match-beginning", TicketEscapeClass::Buffer),
    ("match-end", TicketEscapeClass::Buffer),
    ("match-string", TicketEscapeClass::Buffer),
    ("match-data", TicketEscapeClass::Buffer),
    ("set-match-data", TicketEscapeClass::Buffer),
    ("indent-to", TicketEscapeClass::Buffer),
    ("current-column", TicketEscapeClass::Buffer),
    ("move-to-column", TicketEscapeClass::Buffer),
];

fn build_subr_name_map() -> FxHashMap<&'static str, TicketEscapeClass> {
    let mut map: FxHashMap<&'static str, TicketEscapeClass> = FxHashMap::default();
    for &(name, class) in EXPLICIT_SUBR_CLASSES {
        map.insert(name, class);
    }
    // Inventory sealed/world classifications take precedence over the fallback
    // list (matching the prior `classify_subr_name` order).
    for (idx, entry) in inventory().iter().enumerate() {
        if entry.kind != CatalogKind::Primitive {
            continue;
        }
        let Some(slot) = primitive_slot(idx) else {
            continue;
        };
        let class = match slot.arm {
            ParallelArm::Sealed(SealedAuthority::HashRead) => Some(TicketEscapeClass::Hash),
            ParallelArm::Sealed(SealedAuthority::ConsAllocation) => {
                Some(TicketEscapeClass::ConsAlloc)
            }
            ParallelArm::Sealed(SealedAuthority::ConsFieldWrite) => {
                Some(TicketEscapeClass::SetcarWrite)
            }
            ParallelArm::World(WorldSplit::PlainVar(_)) => Some(TicketEscapeClass::Specials),
            _ => None,
        };
        if let Some(class) = class {
            map.insert(entry.name, class);
        }
    }
    map
}

fn subr_name_map() -> &'static FxHashMap<&'static str, TicketEscapeClass> {
    static MAP: OnceLock<FxHashMap<&'static str, TicketEscapeClass>> = OnceLock::new();
    MAP.get_or_init(build_subr_name_map)
}

/// Dense `SymId`-indexed classification table initialized once per process.
///
/// `SymId` is append-only and monotonic for the process lifetime, so every
/// non-`OtherWorld` primitive gets a permanent slot in this flat byte table;
/// any unmapped `SymId` (e.g. `number-to-string`, `string-to-number`) resolves
/// to `TicketEscapeClass::OtherWorld` in one bounds check + one byte load with
/// zero interner lookups, hashing, or string comparisons.
fn subr_sym_table() -> &'static [u8] {
    static TABLE: OnceLock<Box<[u8]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut pairs: Vec<(usize, u8)> = Vec::new();
        let mut max_id = 0usize;
        for (&name, &class) in subr_name_map() {
            let id = intern(name).to_raw() as usize;
            if id > max_id {
                max_id = id;
            }
            pairs.push((id, class as u8));
        }
        let mut table = vec![TicketEscapeClass::OtherWorld as u8; max_id.saturating_add(1)];
        for (id, tag) in pairs {
            table[id] = tag;
        }
        table.into_boxed_slice()
    })
}

/// Classify a primitive subr by `SymId` in O(1) without string lookup.
#[inline]
pub(crate) fn classify_subr_sym(sym: SymId) -> TicketEscapeClass {
    let table = subr_sym_table();
    let idx = sym.to_raw() as usize;
    if idx < table.len() {
        TicketEscapeClass::from_u8(table[idx]).unwrap_or(TicketEscapeClass::OtherWorld)
    } else {
        TicketEscapeClass::OtherWorld
    }
}

/// Classify a primitive subr by Lisp name in O(1).
#[cold]
pub(crate) fn classify_subr_name(name: &str) -> TicketEscapeClass {
    subr_name_map()
        .get(name)
        .copied()
        .unwrap_or(TicketEscapeClass::OtherWorld)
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
        return EscapeAttribution::per_op(classify_subr_sym(subr_sym));
    }

    let is_structural_call_escape = matches!(
        call_escape,
        Some(
            CallEscape::Depth
                | CallEscape::WrongNargs
                | CallEscape::ColdAdmission
                | CallEscape::CompilerOverrides
                | CallEscape::PrimitiveSignaled
        )
    );
    if is_structural_call_escape {
        return EscapeAttribution::per_op(TicketEscapeClass::OtherWorld);
    }
    // A body kept off the owner by a variable opcode (PVM step 5a): the
    // whole callee is the specials escape, whatever else it does.
    if matches!(call_escape, Some(CallEscape::VariableOp(_))) {
        return EscapeAttribution::unadmitted_callee(TicketEscapeClass::Specials);
    }

    if let Some(bc) = resolved.bytecode_data_if_materialized() {
        return EscapeAttribution::unadmitted_callee(classify_bytecode_unadmitted(bc));
    }

    EscapeAttribution::unadmitted_callee(TicketEscapeClass::OtherWorld)
}

/// Classify a parallel thread entry function that [`super::owner_local::admitted_entry`]
/// refused to enter owner-locally (entire thread body runs serially), for
/// REASON.
#[cold]
pub(crate) fn classify_entry_refusal(
    ctx: &Context,
    function: Value,
    reason: super::driver_core::OwnerEntryRefusal,
) -> EscapeAttribution {
    if reason == super::driver_core::OwnerEntryRefusal::VariableOp {
        return EscapeAttribution::unadmitted_callee(TicketEscapeClass::Specials);
    }
    classify_callee_escape(ctx, function, None)
}
